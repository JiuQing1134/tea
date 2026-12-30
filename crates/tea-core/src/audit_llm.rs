//! Kernel-side [`tea_tools::audit_llm::AuditLlm`] implementation.
//!
//! The audit gate (used by `plugin_market` installs / enables) asks the
//! summarizer-role model (or the main model when no summarizer role is
//! configured) to review one third-party artifact. This bridges the kernel's
//! `Arc<dyn Provider>` into the async trait the tools see on their `ToolCtx`.

use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tea_llm::provider::{ModelRequest, Provider, StreamEvent};
use tea_protocol::Message;
use tea_tools::audit_llm::AuditLlm;
use tokio_util::sync::CancellationToken;

/// Audit timeout per model call (matches the CLI audit gate).
pub const AUDIT_TIMEOUT_SECS: u64 = 30;

/// Provider-backed audit LLM attached to per-step `ToolCtx` by the kernel.
pub struct ProviderAuditLlm {
    pub provider: Arc<dyn Provider>,
    pub model: String,
}

#[async_trait]
impl AuditLlm for ProviderAuditLlm {
    async fn complete(&self, system: &str, user: &str) -> Result<String, String> {
        let req = ModelRequest {
            model: self.model.clone(),
            messages: vec![Message::system(system), Message::user(user)],
            tools: Vec::new(),
            max_output_tokens: Some(1024),
            temperature: Some(0.0),
            reasoning_effort: None,
        };
        let fut = async {
            let mut stream = self.provider.stream(req, CancellationToken::new()).await.map_err(|e| format!("audit model request failed: {e}"))?;
            let mut text = String::new();
            while let Some(item) = futures_util::StreamExt::next(&mut stream).await {
                match item {
                    Ok(StreamEvent::TextDelta { text: t }) => text.push_str(&t),
                    Ok(_) => {}
                    Err(e) => return Err(format!("audit model stream failed: {e}")),
                }
            }
            Ok(text)
        };
        match tokio::time::timeout(Duration::from_secs(AUDIT_TIMEOUT_SECS), fut).await {
            Ok(r) => r,
            Err(_) => Err(format!("audit model timed out after {AUDIT_TIMEOUT_SECS}s")),
        }
    }

    fn model_name(&self) -> String {
        self.model.clone()
    }
}
