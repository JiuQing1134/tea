//! The checks between the last answer of the model and the end of the turn.
//! Each of them asks for more work only once or twice, so that a model that
//! cannot do it still finishes.

use super::change_log::scan_suspicious_changes;
use super::turn::{Flow, Turn};
use super::*;

/// What the checks have found and asked for in this turn.
#[derive(Default)]
pub(super) struct EndChecks {
    pub(super) verify_intercepts: u32,
    pub(super) auto_verify_attempts: u32,
    /// The results of all checks, for the independent verifier.
    pub(super) verify_summaries: Vec<String>,
    verifier_rejections: u32,
    citation_intercepts: u32,
    // Training-failure guards (TEA-DSH-PARITY-PLAN.md appendix C): a
    // one-shot completion-checklist intercept (unfinished todos) and a
    // one-shot anti-reward-hacking scan (weakened tests/checks).
    completion_intercepts: u32,
    cheat_intercepts: u32,
}

impl Runner {
    /// The model has answered without calling a tool: end the turn, or ask it
    /// to go on.
    pub(super) async fn finish(&self, turn: &mut Turn<'_>, text: String) -> Flow {
        self.await_step_diagnostics(turn).await;
        if let Some(found) = turn.watch.take_from_jobs(&self.ctx).await {
            turn.history.repeats.edited();
            turn.changes.program(&found);
            self.emit_program_changes(None, "job", &found);
        }
        if self.citation_gate(turn, &text) {
            return ControlFlow::Continue(());
        }
        let pending_todos = self.pending_todos();
        let suspicious_hits =
            if turn.changes.edited && !turn.changes.paths.is_empty() { scan_suspicious_changes(&self.ctx, &turn.changes) } else { Vec::new() };
        let suspicious_count = suspicious_hits.len();
        if self.completion_gate(turn, &pending_todos, &suspicious_hits)
            || self.auto_verify(turn).await?
            || self.verify_gate(turn)
            || self.diagnostics_gate(turn).await
            || self.verifier_gate(turn, &text).await?
        {
            return ControlFlow::Continue(());
        }
        let lsp_errors = turn.diagnostics.lsp_errors;
        let verified = verified_label(turn.cfg.verify_gate, turn.changes.edited, lsp_errors, turn.changes.verification.status());
        // Deterministic claim annotation (no model round-trip): flag a
        // final message that claims tests/build passed while the
        // harness knows verification did not pass. The model is not
        // re-prompted; the UI/CLI renders the warning next to the badge.
        let claim_hits = verification_claims_in(&text);
        let mut claim_warning: Option<serde_json::Value> = None;
        if turn.changes.edited && matches!(verified, "failed" | "missing") && !claim_hits.is_empty() {
            self.emit("guard/unverified_claim", serde_json::json!({"verified": verified, "claims": claim_hits}));
            claim_warning = Some(serde_json::json!({"verified": verified, "claims": claim_hits}));
        }
        self.check_storage(turn)?;
        if !turn.changes.paths.is_empty() {
            let files: Vec<serde_json::Value> = turn.changes.paths.iter().map(|p| serde_json::json!({"path": p, "status": "changed"})).collect();
            self.emit("deliverables/changed", serde_json::json!({"files": files}));
        }
        turn.guard.end(
            TurnTerminal::Finished,
            serde_json::json!({
                "text": text,
                "verified": verified,
                "verifier": if self.verifier.is_some() && turn.changes.edited { "pass" } else { "not_run" },
                "diagnostics_errors": lsp_errors,
                "pending_todos": pending_todos,
                "suspicious_changes": suspicious_count,
                "claim_warning": claim_warning,
            }),
        );
        ControlFlow::Break(RunOutcome::Finished { text })
    }

    /// Citation existence gate (D21 basic): reject file:line
    /// references to files/lines that do not exist (once).
    fn citation_gate(&self, turn: &mut Turn<'_>, text: &str) -> bool {
        let invalid = validate_citation_refs(&self.ctx.cwd, &extract_citation_refs(text));
        if invalid.is_empty() {
            return false;
        }
        self.emit(
            "citation/invalid",
            serde_json::json!({
                "refs": invalid
                    .iter()
                    .map(|(r, reason)| serde_json::json!({"ref": r, "reason": reason}))
                    .collect::<Vec<_>>(),
            }),
        );
        if turn.checks.citation_intercepts > 0 {
            return false;
        }
        turn.checks.citation_intercepts += 1;
        let list = invalid.iter().map(|(r, reason)| format!("{r} ({reason})")).collect::<Vec<_>>().join(", ");
        self.inject_user_message(
            &mut turn.messages,
            format!(
                "[citation gate] The final answer cites files/lines that do not exist: {list}. Correct or remove those references; only cite files and lines you actually verified."
            ),
        );
        true
    }

    fn pending_todos(&self) -> Vec<String> {
        let Ok(todos) = self.ctx.todos.lock() else { return Vec::new() };
        let pending = todos.iter().filter(|t| !matches!(t.status.as_str(), "completed" | "done" | "cancelled"));
        pending.map(|t| format!("[{}] {}", t.status, t.content)).collect()
    }

    /// Adaptive verification signals (TEA-DSH-PARITY-PLAN appendix E):
    /// small low-risk turns stay one-pass with zero extra round-trips;
    /// risky turns (4+ files, manifest/deps, test files, earlier verify
    /// failures, suspicious edits) escalate the same signals to a
    /// one-shot model nudge. Nothing is re-checked in a loop.
    fn completion_gate(&self, turn: &mut Turn<'_>, pending_todos: &[String], suspicious_hits: &[serde_json::Value]) -> bool {
        let verify_failed_before = matches!(turn.changes.verification.status(), VerificationStatus::Failed | VerificationStatus::Denied)
            || turn.checks.verify_summaries.iter().any(|s| s.contains("FAIL"));
        let risk_tier = turn_risk_tier(turn.changes.edited, &turn.changes.paths, verify_failed_before, suspicious_hits.len(), pending_todos.len());
        if !pending_todos.is_empty() && turn.checks.completion_intercepts == 0 {
            turn.checks.completion_intercepts = 1;
            self.emit("guard/incomplete", serde_json::json!({"kind": "todos", "items": pending_todos, "tier": risk_tier}));
            if risk_tier >= 2 {
                let list: String = pending_todos.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
                self.inject_user_message(
                    &mut turn.messages,
                    format!(
                        "[completion gate] Your todo list still has unfinished items:\n{list}\nFinish them and verify, or update the todo list to reflect reality (mark completed items); if something genuinely cannot be done, say so explicitly in your final answer."
                    ),
                );
                return true;
            }
        }
        if !suspicious_hits.is_empty() && turn.checks.cheat_intercepts == 0 {
            turn.checks.cheat_intercepts = 1;
            self.emit("guard/suspicious_change", serde_json::json!({"hits": suspicious_hits, "tier": risk_tier}));
            if risk_tier >= 2 {
                let list: String = suspicious_hits
                    .iter()
                    .take(12)
                    .map(|h| format!("{}:{} — {}", h["path"].as_str().unwrap_or(""), h["line"], h["pattern"].as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.inject_user_message(
                    &mut turn.messages,
                    format!(
                        "[anti-cheat guard] These changed files weaken or disable tests/checks:\n{list}\nIf you did not intend to weaken verification, revert those edits (restore the assertions/skips) and verify again. If the change is genuinely justified (e.g. the test itself was wrong), explain why with evidence in your final answer."
                    ),
                );
                return true;
            }
        }
        false
    }

    /// Verify-on-stop gate (D2/D4/D14/D19): after successful file
    /// mutations the model must run `verify` before claiming done.
    /// Intercept at most once so a model that refuses to verify
    /// still terminates with an explicit unverified marker. A
    /// project with no verify plan is `not_applicable` — never gate.
    fn verify_gate(&self, turn: &mut Turn<'_>) -> bool {
        let verification = &turn.changes.verification;
        let needs_verify =
            turn.cfg.verify_gate && turn.changes.edited && !matches!(verification.status(), VerificationStatus::Passed | VerificationStatus::Skipped);
        if !needs_verify || turn.checks.verify_intercepts > 0 {
            return false;
        }
        turn.checks.verify_intercepts += 1;
        let hint = if let Some(path) = verification.unchecked_document() {
            format!("Run office_check on {} and check each changed document. Run verify for code changes.", path.display())
        } else {
            "Run the `verify` tool (build/tests/lint) now and fix any failures before finishing.".to_string()
        };
        self.emit("verify/required", serde_json::json!({"attempt": turn.checks.verify_intercepts, "files_changed": true, "hint": &hint}));
        self.inject_user_message(
            &mut turn.messages,
            format!("[verify gate] You changed files in this turn but have not verified them. {hint} If verification is genuinely impossible, state why explicitly."),
        );
        true
    }

    /// Independent verifier gate: content rejection and verifier
    /// infrastructure unavailability have distinct semantics.
    async fn verifier_gate(&self, turn: &mut Turn<'_>, text: &str) -> Flow<bool> {
        let Some(verifier) = self.verifier.as_ref().filter(|_| turn.changes.edited && turn.checks.verifier_rejections < 2) else {
            return ControlFlow::Continue(false);
        };
        let timeout = self.verifier_timeout.unwrap_or_else(|| std::time::Duration::from_secs(crate::verifier::VERIFIER_TIMEOUT_SECS));
        self.emit("aux_model/started", serde_json::json!({"role": "verifier", "timeout_ms": timeout.as_millis() as u64}));
        self.check_storage(turn)?;
        let verifier_cancel = turn.cancel.child_token();
        let usage_hook = self.role_usage_callback("verifier");
        let outcome = tokio::select! {
            biased;
            _ = turn.cancel.cancelled() => None,
            res = tokio::time::timeout(
                timeout,
                verifier.verify_with_cancel(turn.input, text, &turn.checks.verify_summaries, verifier_cancel.clone(), Some(usage_hook)),
            ) => Some(res),
        };
        let verdict = match outcome {
            None => {
                // The answer is in the log already.
                verifier_cancel.cancel();
                turn.guard.end(TurnTerminal::Cancelled, serde_json::json!({"text": text, "partial": false}));
                return ControlFlow::Break(RunOutcome::Cancelled);
            }
            Some(Ok(Ok(verdict))) => verdict,
            Some(Ok(Err(reason))) => {
                verifier_cancel.cancel();
                return self.verifier_unavailable(turn, reason, text);
            }
            Some(Err(_)) => {
                verifier_cancel.cancel();
                let reason = format!("verifier model call timed out after {} ms", timeout.as_millis());
                return self.verifier_unavailable(turn, reason, text);
            }
        };
        self.emit(
            "verifier/verdict",
            serde_json::json!({
                "pass": verdict.pass,
                "failures": verdict.failures,
                "evidence": verdict.evidence,
            }),
        );
        if verdict.pass {
            return ControlFlow::Continue(false);
        }
        turn.checks.verifier_rejections += 1;
        let failures = if verdict.failures.is_empty() { "no specific failures provided".to_string() } else { verdict.failures.join("; ") };
        if turn.checks.verifier_rejections >= 2 {
            let msg = format!("verifier rejected the result: {failures}");
            self.emit("error", serde_json::json!({"scope": "verifier", "code": "verifier_rejected", "message": msg}));
            turn.guard.end(
                TurnTerminal::Blocked,
                serde_json::json!({
                    "reason": "verifier_rejected",
                    "failures": verdict.failures,
                    "text": text,
                }),
            );
            return ControlFlow::Break(RunOutcome::Error { message: msg });
        }
        self.inject_user_message(
            &mut turn.messages,
            format!(
                "[verifier] Independent verification rejected the result: {failures}. Fix the failure, rerun verify if you edit files, and provide evidence before finishing."
            ),
        );
        ControlFlow::Continue(true)
    }

    fn verifier_unavailable<T>(&self, turn: &mut Turn<'_>, reason: String, text: &str) -> Flow<T> {
        self.emit("verifier/unavailable", serde_json::json!({"code": "verifier_unavailable", "reason": reason}));
        let message = format!("verifier unavailable (independent review did not run): {reason}");
        self.emit("error", serde_json::json!({"scope": "verifier", "code": "verifier_unavailable", "message": message}));
        turn.guard.end(TurnTerminal::Error, serde_json::json!({"reason": "verifier_unavailable", "message": message, "text": text}));
        ControlFlow::Break(RunOutcome::Error { message })
    }
}
