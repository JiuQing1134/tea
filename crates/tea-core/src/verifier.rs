//! Independent verifier role (Phase 0 / D2/D14/D19).
//!
//! The model that wrote the change must not be the only judge of whether the
//! task is done. A `Verifier` receives the original task, the final answer and
//! the harness-generated verify summaries, and returns a structured verdict.
//! The kernel refuses to finish while the verifier rejects.

use crate::aux_model::Question;
use crate::trace::{CallRole, TraceTarget};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tea_llm::provider::Provider;
use tea_protocol::Message;
use tokio_util::sync::CancellationToken;

/// Wall-clock bound for one verifier model call (request establishment plus
/// the full streamed verdict). The kernel also races the call against the
/// turn's cancellation token; an infrastructure timeout/cancel is reported
/// separately as `verifier_unavailable` (never as author model rejection).
pub const VERIFIER_TIMEOUT_SECS: u64 = 120;

pub const VERIFIER_SYSTEM_PROMPT: &str = "You are an independent verifier. You did not write the code and you must not trust the author's claims. \
Given the task, the final answer, and the harness verify evidence, decide whether the task is actually complete. \
Reject if: the answer claims something the evidence does not prove, verification is missing or failed, required files/behavior are unverified, or the answer is vague. \
Return ONLY strict JSON of the form {\"pass\": true|false, \"failures\": [\"...\"], \"evidence\": [\"...\"]}.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyVerdict {
    pub pass: bool,
    #[serde(default)]
    pub failures: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
}

impl VerifyVerdict {
    pub fn passed() -> Self {
        Self { pass: true, failures: Vec::new(), evidence: Vec::new() }
    }
    pub fn rejected(failures: Vec<String>) -> Self {
        Self { pass: false, failures, evidence: Vec::new() }
    }
}

#[async_trait]
pub trait Verifier: Send + Sync {
    async fn verify(&self, task: &str, final_text: &str, evidence: &[String]) -> VerifyVerdict;

    /// Cancellable variant for Runner. `Err` is reserved for infrastructure
    /// failures (cancel/transport/timeout); invalid model verdict JSON remains
    /// a fail-closed `Ok(rejected)` verdict. Default implementation preserves
    /// compatibility with existing custom `Verifier` implementors.
    async fn verify_with_cancel(
        &self,
        task: &str,
        final_text: &str,
        evidence: &[String],
        cancel: CancellationToken,
        on_usage: Option<crate::usage::UsageCallback>,
    ) -> Result<VerifyVerdict, String> {
        let _ = (cancel, on_usage);
        Ok(self.verify(task, final_text, evidence).await)
    }
}

/// Parse a verifier response (tolerates markdown code fences / surrounding text).
pub fn parse_verdict(text: &str) -> Result<VerifyVerdict, String> {
    let start = text.find('{').ok_or_else(|| "no JSON object in verifier response".to_string())?;
    let end = text.rfind('}').ok_or_else(|| "unterminated JSON in verifier response".to_string())?;
    if end < start {
        return Err("invalid JSON boundaries in verifier response".into());
    }
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).map_err(|e| format!("invalid verifier JSON: {e}"))?;
    let pass = value.get("pass").and_then(|v| v.as_bool()).ok_or_else(|| "verifier JSON missing boolean `pass`".to_string())?;
    let strings = |key: &str| -> Vec<String> {
        value.get(key).and_then(|v| v.as_array()).map(|arr| arr.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
    };
    Ok(VerifyVerdict { pass, failures: strings("failures"), evidence: strings("evidence") })
}

/// Verifier backed by a model provider (separate context; no shared history).
pub struct ProviderVerifier {
    provider: Arc<dyn Provider>,
    model: String,
    trace: Option<TraceTarget>,
}

impl ProviderVerifier {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self { provider, model: model.into(), trace: None }
    }

    /// Record every verifier model call into `target` with role
    /// [`CallRole::Verifier`].
    pub fn with_trace(mut self, target: TraceTarget) -> Self {
        self.trace = Some(target);
        self
    }
}

impl ProviderVerifier {
    async fn run_verdict(
        &self,
        task: &str,
        final_text: &str,
        evidence: &[String],
        cancel: CancellationToken,
        on_usage: Option<crate::usage::UsageCallback>,
    ) -> Result<VerifyVerdict, String> {
        let evidence_text = if evidence.is_empty() { "(no harness verify evidence recorded)".to_string() } else { evidence.join("\n") };
        let question = Question {
            who: "verifier",
            model: &self.model,
            messages: vec![
                Message::system(VERIFIER_SYSTEM_PROMPT),
                Message::user(format!(
                    "TASK:\n{task}\n\nFINAL ANSWER:\n{final_text}\n\nHARNESS VERIFY EVIDENCE:\n{evidence_text}\n\nReturn the JSON verdict now."
                )),
            ],
            temperature: 0.0,
            effort: None,
            max_tokens: Some(2048),
            trace: self.trace.as_ref().map(|target| (target, CallRole::Verifier, task)),
            on_usage,
        };
        let text = question.ask(self.provider.as_ref(), &cancel).await?;
        match parse_verdict(&text) {
            Ok(v) => Ok(v),
            Err(e) => Ok(VerifyVerdict::rejected(vec![format!("{e}; raw={}", text.chars().take(200).collect::<String>())])),
        }
    }
}

#[async_trait]
impl Verifier for ProviderVerifier {
    async fn verify(&self, task: &str, final_text: &str, evidence: &[String]) -> VerifyVerdict {
        self.run_verdict(task, final_text, evidence, CancellationToken::new(), None).await.unwrap_or_else(|e| VerifyVerdict::rejected(vec![e]))
    }

    async fn verify_with_cancel(
        &self,
        task: &str,
        final_text: &str,
        evidence: &[String],
        cancel: CancellationToken,
        on_usage: Option<crate::usage::UsageCallback>,
    ) -> Result<VerifyVerdict, String> {
        self.run_verdict(task, final_text, evidence, cancel, on_usage).await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use tea_llm::mock::MockProvider;
    use tea_llm::provider::{ModelRequest, StreamEvent};
    use tea_protocol::Usage;

    #[test]
    fn parses_fenced_and_loose_json() {
        let v = parse_verdict("```json\n{\"pass\": true, \"failures\": [], \"evidence\": [\"cargo test exit 0\"]}\n```").unwrap();
        assert!(v.pass);
        assert_eq!(v.evidence, vec!["cargo test exit 0"]);
        let rejected = parse_verdict("blah {\"pass\": false, \"failures\": [\"no verification\"]} tail").unwrap();
        assert!(!rejected.pass);
        assert_eq!(rejected.failures, vec!["no verification"]);
        assert!(parse_verdict("not json").is_err());
    }

    #[tokio::test]
    async fn provider_verifier_parses_verdict() {
        let provider: Arc<dyn Provider> =
            Arc::new(MockProvider::new(vec![MockProvider::text(r#"{"pass": true, "failures": [], "evidence": ["verify PASSED"]}"#)]));
        let verifier = ProviderVerifier::new(provider, "mock-verifier");
        let verdict = verifier.verify("fix bug", "done", &["verify PASSED: 2/2".into()]).await;
        assert!(verdict.pass, "{verdict:?}");
    }

    #[tokio::test]
    async fn provider_verifier_fails_closed_on_garbage() {
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![MockProvider::text("looks fine to me")]));
        let verifier = ProviderVerifier::new(provider, "mock-verifier");
        let verdict = verifier.verify("fix bug", "done", &[]).await;
        assert!(!verdict.pass);
        assert!(verdict.failures[0].contains("no JSON"));
    }

    struct VerifierUsageThenStall;

    #[async_trait]
    impl Provider for VerifierUsageThenStall {
        async fn stream(&self, _req: ModelRequest, _cancel: CancellationToken) -> Result<tea_llm::provider::EventStream, tea_llm::provider::LlmError> {
            let first = vec![Ok(StreamEvent::Usage { usage: Usage { input_tokens: 20, output_tokens: 0, cache_read_tokens: 0, cache_creation_tokens: 0 } })];
            Ok(Box::pin(futures_util::stream::iter(first).chain(futures_util::stream::pending())))
        }
    }

    #[tokio::test]
    async fn verifier_split_usage_emits_one_report_and_drop_timeout_flushes_partial() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        let hook: crate::usage::UsageCallback = Arc::new(move |u| sink.lock().unwrap().push(u.clone()));
        let mut script = MockProvider::text(r#"{"pass": true, "failures": [], "evidence": ["ok"]}"#);
        script.insert(0, StreamEvent::Usage { usage: Usage { input_tokens: 20, output_tokens: 0, cache_read_tokens: 2, cache_creation_tokens: 1 } });
        script.insert(1, StreamEvent::Usage { usage: Usage { input_tokens: 0, output_tokens: 5, cache_read_tokens: 0, cache_creation_tokens: 0 } });
        let verifier = ProviderVerifier::new(Arc::new(MockProvider::new(vec![script])), "mock-verifier");
        let verdict = verifier.verify_with_cancel("fix", "done", &[], CancellationToken::new(), Some(hook.clone())).await.unwrap();
        assert!(verdict.pass, "{verdict:?}");
        assert_eq!(seen.lock().unwrap().as_slice(), &[Usage { input_tokens: 20, output_tokens: 5, cache_read_tokens: 2, cache_creation_tokens: 1 }]);

        seen.lock().unwrap().clear();
        let staller = ProviderVerifier::new(Arc::new(VerifierUsageThenStall), "mock-verifier");
        let timed =
            tokio::time::timeout(std::time::Duration::from_millis(40), staller.verify_with_cancel("fix", "done", &[], CancellationToken::new(), Some(hook)))
                .await;
        assert!(timed.is_err(), "outer timeout must cancel verifier future");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Usage { input_tokens: 20, output_tokens: 0, cache_read_tokens: 0, cache_creation_tokens: 0 }],
            "dropping verifier future via outer timeout flushes partial usage once"
        );
    }
}
