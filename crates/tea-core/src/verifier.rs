//! Independent verifier role (Phase 0 / D2/D14/D19).
//!
//! The model that wrote the change must not be the only judge of whether the
//! task is done. A `Verifier` receives the original task, the final answer and
//! the harness-generated verify summaries, and returns a structured verdict.
//! The kernel refuses to finish while the verifier rejects.

use crate::trace::{CallRole, TraceResponse, TraceSource, TraceTarget};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tea_llm::provider::{ModelRequest, Provider, StreamEvent};
use tea_protocol::{FinishReason, Message, Usage};
use tokio_util::sync::CancellationToken;

/// Wall-clock bound for one verifier model call (request establishment plus
/// the full streamed verdict). The kernel also races the call against the
/// turn's cancellation token; a timeout fails closed as a rejection.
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

#[async_trait]
impl Verifier for ProviderVerifier {
    async fn verify(&self, task: &str, final_text: &str, evidence: &[String]) -> VerifyVerdict {
        let evidence_text = if evidence.is_empty() { "(no harness verify evidence recorded)".to_string() } else { evidence.join("\n") };
        let req = ModelRequest {
            model: self.model.clone(),
            messages: vec![
                Message::system(VERIFIER_SYSTEM_PROMPT),
                Message::user(format!(
                    "TASK:\n{task}\n\nFINAL ANSWER:\n{final_text}\n\nHARNESS VERIFY EVIDENCE:\n{evidence_text}\n\nReturn the JSON verdict now."
                )),
            ],
            tools: Vec::new(),
            max_output_tokens: Some(800),
            temperature: Some(0.0),
            reasoning_effort: None,
        };
        let mut stream = match self.provider.stream(req.clone(), CancellationToken::new()).await {
            Ok(s) => s,
            Err(e) => {
                return VerifyVerdict::rejected(vec![format!("verifier model call failed: {e}")]);
            }
        };
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut reasoning_signature: Option<String> = None;
        let mut usage: Option<Usage> = None;
        let mut finish_reason: Option<FinishReason> = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::TextDelta { text: t }) => text.push_str(&t),
                Ok(StreamEvent::ReasoningDelta { text: t }) => reasoning.push_str(&t),
                Ok(StreamEvent::ReasoningSignature { signature }) => match &mut reasoning_signature {
                    Some(sig) => sig.push_str(&signature),
                    None => reasoning_signature = Some(signature),
                },
                Ok(StreamEvent::Usage { usage: u }) => usage = Some(u),
                Ok(StreamEvent::Finish { reason, .. }) => finish_reason = Some(reason),
                Ok(_) => {}
                Err(e) => {
                    return VerifyVerdict::rejected(vec![format!("verifier stream failed: {e}")]);
                }
            }
        }
        if let Some(target) = &self.trace {
            let response = TraceResponse {
                text: text.clone(),
                reasoning: if reasoning.is_empty() { None } else { Some(reasoning) },
                reasoning_signature,
                tool_calls: Vec::new(),
                finish_reason: finish_reason.map(crate::trace::finish_reason_key),
                usage: usage.as_ref().map(crate::trace::usage_view),
                tool_results: Vec::new(),
            };
            crate::trace::record_if_enabled(Some(target), TraceSource::Tea, CallRole::Verifier, None, Some(task), &req, &response);
        }
        match parse_verdict(&text) {
            Ok(v) => v,
            Err(e) => VerifyVerdict::rejected(vec![format!("{e}; raw={}", text.chars().take(200).collect::<String>())]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_llm::mock::MockProvider;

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
}
