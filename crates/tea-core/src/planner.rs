//! Planner role (Phase 0 / D4/D19): before acting, turn the task into an
//! explicit goal + Done checklist + steps. The kernel injects the rendered
//! checklist so completion can be checked against criteria instead of vibes.
//! When the planner call fails or returns invalid JSON the turn continues with
//! a `plan/fallback` event (never silently blocks).

use crate::aux_model::Question;
use crate::trace::{CallRole, TraceTarget};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tea_llm::provider::Provider;
use tea_protocol::Message;
use tokio_util::sync::CancellationToken;

pub const PLANNER_SYSTEM_PROMPT: &str = "You are the planner role of a coding/office agent harness. \
Do NOT solve the task yet. Turn it into a short plan with verifiable Done criteria. \
Return ONLY strict JSON: {\"goal\": string, \"done_criteria\": [string], \"steps\": [string]}. \
Each done criterion must be something the harness can check (a command, test, file content, slide count, etc.).";

/// Default wall-clock budget for one planner call (connect + stream). Mirrors
/// the summarizer's 20s timeout: a slow/stuck planner must never hold up the
/// turn — on timeout the kernel emits `plan/fallback` and proceeds.
pub const PLANNER_TIMEOUT_SECS: u64 = 25;

/// Request length (in chars) above which a follow-up request is treated as
/// complex enough to justify an extra planner model call.
pub const PLANNER_COMPLEX_MIN_CHARS: usize = 160;

/// Heuristic: does a follow-up user request look complex enough that a plan
/// is worth an extra model call? Long requests, multi-line requests, several
/// questions, or an enumerated list count as complex; short single-line
/// commands ("fix it", "run the tests") do not.
pub fn request_is_complex(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.chars().count() >= PLANNER_COMPLEX_MIN_CHARS {
        return true;
    }
    let non_empty_lines = trimmed.lines().filter(|l| !l.trim().is_empty()).count();
    if non_empty_lines >= 3 {
        return true;
    }
    let questions = trimmed.matches('?').count() + trimmed.matches('？').count();
    if questions >= 2 {
        return true;
    }
    let list_items = trimmed
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("- ") || t.starts_with("* ") || (t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) && t.contains(". "))
        })
        .count();
    list_items >= 2
}

/// On-demand planner gating: run the planner on the first turn of a session
/// (no prior assistant messages) or when a follow-up request is complex.
/// Simple follow-ups skip the extra model call.
pub fn should_plan(has_prior_assistant: bool, input: &str) -> bool {
    !has_prior_assistant || request_is_complex(input)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub goal: String,
    #[serde(default)]
    pub done_criteria: Vec<String>,
    #[serde(default)]
    pub steps: Vec<String>,
}

pub fn parse_plan(text: &str) -> Result<Plan, String> {
    let start = text.find('{').ok_or_else(|| "planner response has no JSON object".to_string())?;
    let end = text.rfind('}').ok_or_else(|| "planner response has unterminated JSON".to_string())?;
    if end < start {
        return Err("invalid planner JSON boundaries".into());
    }
    let plan: Plan = serde_json::from_str(&text[start..=end]).map_err(|e| format!("invalid planner JSON: {e}"))?;
    if plan.done_criteria.is_empty() {
        return Err("planner returned no done_criteria".into());
    }
    Ok(plan)
}

pub fn render_plan_message(plan: &Plan) -> String {
    let mut out = String::from("[plan] Done checklist (verify against these before finishing):\n");
    if !plan.goal.trim().is_empty() {
        out.push_str(&format!("Goal: {}\n", plan.goal.trim()));
    }
    out.push_str("Done criteria:\n");
    for c in &plan.done_criteria {
        out.push_str(&format!("- [ ] {c}\n"));
    }
    if !plan.steps.is_empty() {
        out.push_str("Steps:\n");
        for (i, s) in plan.steps.iter().enumerate() {
            out.push_str(&format!("{}. {s}\n", i + 1));
        }
    }
    out.trim_end().to_string()
}

pub struct Planner {
    provider: Arc<dyn Provider>,
    model: String,
    /// Optional trace destination plus the user's original input.
    trace: Option<(TraceTarget, String)>,
}

impl Planner {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self { provider, model: model.into(), trace: None }
    }

    /// Record every planner model call into `target` (role
    /// [`CallRole::Planner`]) with `user_input` as the originating request.
    pub fn with_trace(mut self, target: TraceTarget, user_input: impl Into<String>) -> Self {
        self.trace = Some((target, user_input.into()));
        self
    }

    /// Plan with a fresh (never-cancelled) token and the default timeout.
    pub async fn plan(&self, task: &str) -> Result<Plan, String> {
        self.plan_with_timeout(task, CancellationToken::new(), Duration::from_secs(PLANNER_TIMEOUT_SECS)).await
    }

    /// Plan with the caller's cancellation token and the default timeout.
    pub async fn plan_with_cancel(&self, task: &str, cancel: CancellationToken) -> Result<Plan, String> {
        self.plan_with_timeout(task, cancel, Duration::from_secs(PLANNER_TIMEOUT_SECS)).await
    }

    /// Plan with the caller's cancellation token and an explicit timeout.
    /// Cancellation and timeout both return `Err` promptly (the kernel then
    /// emits `plan/fallback` — or, for cancellation, ends the turn as
    /// cancelled — and never fails the turn because of the planner).
    pub async fn plan_with_timeout(&self, task: &str, cancel: CancellationToken, timeout: Duration) -> Result<Plan, String> {
        self.plan_with_timeout_metered(task, cancel, timeout, None).await
    }

    /// Like `plan_with_timeout`, additionally delivering provider-reported
    /// usage merged per request (Anthropic split input/output reports count as
    /// ONE model request). Flush happens once via RAII even on parse failure,
    /// timeout or cancellation so partial billed usage is not lost.
    pub async fn plan_with_timeout_metered(
        &self,
        task: &str,
        cancel: CancellationToken,
        timeout: Duration,
        on_usage: Option<crate::usage::UsageCallback>,
    ) -> Result<Plan, String> {
        let question = Question {
            who: "planner",
            model: &self.model,
            messages: vec![Message::system(PLANNER_SYSTEM_PROMPT), Message::user(format!("TASK:\n{task}\n\nReturn the JSON plan now."))],
            temperature: 0.0,
            effort: None,
            max_tokens: Some(2048),
            trace: self.trace.as_ref().map(|(target, user_input)| (target, CallRole::Planner, user_input.as_str())),
            on_usage,
        };
        parse_plan(&question.ask_within(timeout, self.provider.as_ref(), &cancel).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use tea_llm::mock::MockProvider;
    use tea_llm::provider::{ModelRequest, StreamEvent};
    use tea_protocol::FinishReason;

    #[test]
    fn parses_plan_and_requires_done_criteria() {
        let p = parse_plan("```json\n{\"goal\":\"fix\",\"done_criteria\":[\"cargo test passes\"],\"steps\":[\"edit\"]}\n```").unwrap();
        assert_eq!(p.done_criteria, vec!["cargo test passes"]);
        let rendered = render_plan_message(&p);
        assert!(rendered.contains("- [ ] cargo test passes"));
        assert!(parse_plan("{\"goal\":\"x\",\"done_criteria\":[]}").is_err());
        assert!(parse_plan("nope").is_err());
    }

    #[tokio::test]
    async fn planner_uses_provider_once() {
        let provider: Arc<dyn Provider> =
            Arc::new(MockProvider::new(vec![MockProvider::text(r#"{"goal":"g","done_criteria":["tests pass"],"steps":["s1"]}"#)]));
        let planner = Planner::new(provider, "mock");
        let plan = planner.plan("do it").await.unwrap();
        assert_eq!(plan.goal, "g");
    }

    /// Provider whose stream never yields anything (simulates a stalled model).
    struct HangingProvider;

    #[async_trait::async_trait]
    impl Provider for HangingProvider {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<tea_llm::provider::EventStream, tea_llm::provider::LlmError> {
            Ok(Box::pin(futures_util::stream::pending()))
        }
    }

    #[tokio::test]
    async fn planner_times_out_and_returns_error() {
        let provider: Arc<dyn Provider> = Arc::new(HangingProvider);
        let planner = Planner::new(provider, "mock");
        let started = std::time::Instant::now();
        let err = planner.plan_with_timeout("do it", CancellationToken::new(), Duration::from_millis(40)).await.unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2), "timeout must fire promptly");
    }

    struct UsageThenStallProvider;

    #[async_trait::async_trait]
    impl Provider for UsageThenStallProvider {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<tea_llm::provider::EventStream, tea_llm::provider::LlmError> {
            let first = vec![Ok(StreamEvent::Usage {
                usage: tea_protocol::Usage { input_tokens: 12, output_tokens: 0, cache_read_tokens: 3, cache_creation_tokens: 1 },
            })];
            Ok(Box::pin(futures_util::stream::iter(first).chain(futures_util::stream::pending())))
        }
    }

    #[tokio::test]
    async fn planner_split_usage_merges_to_one_report_and_timeout_keeps_partial() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let hook: crate::usage::UsageCallback = Arc::new(move |u| sink.lock().unwrap().push(u.clone()));
        let script = vec![
            StreamEvent::Usage { usage: tea_protocol::Usage { input_tokens: 12, output_tokens: 0, cache_read_tokens: 3, cache_creation_tokens: 1 } },
            StreamEvent::Usage { usage: tea_protocol::Usage { input_tokens: 0, output_tokens: 7, cache_read_tokens: 0, cache_creation_tokens: 0 } },
            StreamEvent::text(r#"{"goal":"g","done_criteria":["tests pass"],"steps":["s1"]}"#),
            StreamEvent::finish(FinishReason::Stop),
        ];
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![script]));
        let planner = Planner::new(provider, "mock");
        planner.plan_with_timeout_metered("do it", CancellationToken::new(), Duration::from_secs(2), Some(hook.clone())).await.unwrap();
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[tea_protocol::Usage { input_tokens: 12, output_tokens: 7, cache_read_tokens: 3, cache_creation_tokens: 1 }],
            "Anthropic input+output split must emit ONE merged usage report"
        );

        seen.lock().unwrap().clear();
        let staller: Arc<dyn Provider> = Arc::new(UsageThenStallProvider);
        let planner2 = Planner::new(staller, "mock");
        let err = planner2.plan_with_timeout_metered("do it", CancellationToken::new(), Duration::from_millis(40), Some(hook)).await.unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[tea_protocol::Usage { input_tokens: 12, output_tokens: 0, cache_read_tokens: 3, cache_creation_tokens: 1 }],
            "timeout dropping future must flush observed partial usage once"
        );
    }

    #[tokio::test]
    async fn planner_cancel_stops_promptly() {
        let provider: Arc<dyn Provider> = Arc::new(HangingProvider);
        let planner = Planner::new(provider, "mock");
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            canceller.cancel();
        });
        let started = std::time::Instant::now();
        let err = planner.plan_with_timeout("do it", cancel, Duration::from_secs(30)).await.unwrap_err();
        assert!(err.contains("cancelled"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2), "cancel must stop the planner promptly");
    }

    #[test]
    fn should_plan_first_turn_or_complex_follow_up_only() {
        // First turn (no prior assistant messages): always plan.
        assert!(should_plan(false, "fix it"));
        // Simple follow-ups: skip the extra model call.
        assert!(!should_plan(true, "fix it"));
        assert!(!should_plan(true, "run the tests"));
        assert!(!should_plan(true, "ok"));
        // Complex follow-ups: long, multi-line, multiple questions, or a list.
        let long = "x".repeat(PLANNER_COMPLEX_MIN_CHARS + 1);
        assert!(should_plan(true, &long));
        assert!(should_plan(true, "line one\nline two\nline three"));
        assert!(should_plan(true, "why does this fail? and how should I fix it?"));
        assert!(should_plan(true, "- first item\n- second item"));
        assert!(request_is_complex("1. first\n2. second"));
        assert!(!request_is_complex("   "));
    }
}
