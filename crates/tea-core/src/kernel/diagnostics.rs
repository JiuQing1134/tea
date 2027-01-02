//! What the language server says about the files that a turn has changed. It
//! runs beside the turn, so that a slow server does not hold up the model.

use super::turn::Turn;
use super::*;

type LspWorkerMessage = (u64, Vec<String>, DiagnosticsReport);

#[derive(Default)]
struct LspWorkerTask(Option<tokio::task::JoinHandle<()>>);

impl Drop for LspWorkerTask {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

pub(super) struct StepDiagnostics {
    changed_files: Vec<String>,
    lsp_intercepts: u32,
    lsp_round: u32,
    pub(super) lsp_errors: usize,
    unavailable_emitted: bool,
    tx: tokio::sync::mpsc::UnboundedSender<LspWorkerMessage>,
    rx: tokio::sync::mpsc::UnboundedReceiver<LspWorkerMessage>,
    worker: LspWorkerTask,
    gen: u64,
    applied_gen: u64,
}

impl Default for StepDiagnostics {
    fn default() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            changed_files: Vec::new(),
            lsp_intercepts: 0,
            lsp_round: 0,
            lsp_errors: 0,
            unavailable_emitted: false,
            tx,
            rx,
            worker: LspWorkerTask::default(),
            gen: 0,
            applied_gen: 0,
        }
    }
}

impl StepDiagnostics {
    pub(super) fn file_changed(&mut self, path: &str) {
        if !self.changed_files.iter().any(|changed| changed == path) {
            self.changed_files.push(path.to_string());
        }
    }
}

impl Runner {
    /// Emit `diagnostics/published` (or `diagnostics/unavailable` once per turn).
    fn emit_diagnostics_report(&self, report: &DiagnosticsReport, requested: &[String], round: u32) {
        if !report.available {
            self.emit(
                "diagnostics/unavailable",
                serde_json::json!({
                    "source": "lsp",
                    "round": round,
                    "requested": requested,
                    "reason": report.note.clone().unwrap_or_else(|| "language server unavailable".into()),
                }),
            );
            return;
        }
        let counts = count_diagnostics(&report.diagnostics);
        let mut diags = report.diagnostics.clone();
        diags.truncate(200);
        self.emit(
            "diagnostics/published",
            serde_json::json!({
                "source": "lsp",
                "round": round,
                "available": true,
                "requested": requested,
                "files": report.files,
                "diagnostics": diags,
                "errors": counts.errors,
                "warnings": counts.warnings,
                "total": counts.total,
                "note": report.note,
            }),
        );
    }

    /// Schedule language-server diagnostics for changed files in the
    /// background so slow servers overlap the next model request. Give
    /// fast diagnostics a short bounded window to arrive immediately.
    pub(super) async fn diagnose_changed_files(&self, turn: &mut Turn<'_>) {
        let Some(diag) = &self.diagnostics else { return };
        let state = &mut turn.diagnostics;
        if let Some(old) = state.worker.0.take() {
            old.abort();
        }
        while state.rx.try_recv().is_ok() {}
        state.gen = state.gen.wrapping_add(1).max(1);
        let worker_gen = state.gen;
        let worker_diag = Arc::clone(diag);
        let worker_paths = state.changed_files.clone();
        let worker_tx = state.tx.clone();
        state.worker.0 = Some(tokio::spawn(async move {
            let report = worker_diag.diagnose(&worker_paths).await;
            let _ = worker_tx.send((worker_gen, worker_paths, report));
        }));
        if let Some(handle) = state.worker.0.as_mut() {
            if tokio::time::timeout(std::time::Duration::from_millis(25), handle).await.is_ok() {
                state.worker.0 = None;
            }
        }
        self.drain_step_diagnostics(turn);
    }

    /// Wait a moment for the last report before the turn may end.
    pub(super) async fn await_step_diagnostics(&self, turn: &mut Turn<'_>) {
        if let Some(mut task) = turn.diagnostics.worker.0.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(2), &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
        self.drain_step_diagnostics(turn);
    }

    pub(super) fn drain_step_diagnostics(&self, turn: &mut Turn<'_>) {
        while let Ok((gen, paths, report)) = turn.diagnostics.rx.try_recv() {
            if gen != turn.diagnostics.gen || gen <= turn.diagnostics.applied_gen {
                continue;
            }
            turn.diagnostics.applied_gen = gen;
            self.apply_step_diagnostics_report(&report, &paths, turn);
        }
    }

    /// Apply a completed background diagnostics report for the current turn.
    fn apply_step_diagnostics_report(&self, report: &DiagnosticsReport, paths: &[String], turn: &mut Turn<'_>) {
        let state = &mut turn.diagnostics;
        state.lsp_round += 1;
        if report.available {
            state.unavailable_emitted = false;
            self.emit_diagnostics_report(report, paths, state.lsp_round);
            let counts = count_diagnostics(&report.diagnostics);
            state.lsp_errors = counts.errors;
            if counts.errors > 0 {
                let lines = report.format_lines(8);
                self.inject_user_message(
                    &mut turn.messages,
                    format!(
                        "[diagnostics] The language server reported {} error(s) in changed files:\n{}\nFix these errors before finishing, then run verify.",
                        counts.errors,
                        lines.join("\n")
                    ),
                );
            }
        } else {
            state.lsp_errors = 0;
            if !state.unavailable_emitted {
                state.unavailable_emitted = true;
                self.emit_diagnostics_report(report, paths, state.lsp_round);
            }
        }
    }

    /// Diagnostics gate: if the latest language-server pass reported
    /// errors in changed files, refresh once and intercept once so
    /// the model can fix them instead of finishing on red squiggles.
    /// `true`: the model has been asked to go on.
    pub(super) async fn diagnostics_gate(&self, turn: &mut Turn<'_>) -> bool {
        let state = &mut turn.diagnostics;
        if !(turn.cfg.verify_gate && turn.changes.edited && state.lsp_errors > 0 && state.lsp_intercepts == 0) {
            return false;
        }
        let Some(diag) = &self.diagnostics else { return false };
        state.lsp_intercepts += 1;
        state.lsp_round += 1;
        let Ok(report) = tokio::time::timeout(std::time::Duration::from_secs(2), diag.diagnose(&state.changed_files)).await else {
            return false;
        };
        self.emit_diagnostics_report(&report, &state.changed_files, state.lsp_round);
        let counts = count_diagnostics(&report.diagnostics);
        state.lsp_errors = counts.errors;
        if !(report.available && counts.errors > 0) {
            return false;
        }
        let lines = report.format_lines(8);
        self.emit(
            "diagnostics/required",
            serde_json::json!({
                "attempt": state.lsp_intercepts,
                "errors": counts.errors,
                "warnings": counts.warnings,
                "hint": "fix language server errors in changed files before finishing",
            }),
        );
        self.inject_user_message(
            &mut turn.messages,
            format!(
                "[diagnostics gate] The language server still reports {} error(s) in your changed files:\n{}\nFix them, then verify and finish. If an error is genuinely irrelevant (e.g. a stale index), state why explicitly.",
                counts.errors,
                lines.join("\n")
            ),
        );
        true
    }
}
