//! LLM bridge for the audit gate inside tools.
//!
//! Tools cannot own an LLM provider (the kernel does), so the kernel attaches
//! an [`AuditLlm`] to the per-turn `ToolCtx` when a provider is available.
//! `tea-tools` tools that install third-party artifacts (the `plugin_market`
//! tool) call [`AuditLlm::complete`] to run the audit prompt through the
//! configured summarizer-role model (or the main model when no summarizer is
//! configured).

use async_trait::async_trait;

/// One prompt/response round-trip used by the audit gate.
#[async_trait]
pub trait AuditLlm: Send + Sync {
    /// Send a system + user prompt and return the complete text response.
    async fn complete(&self, system: &str, user: &str) -> Result<String, String>;

    /// Model id recorded in the audit ledger (for traceability).
    fn model_name(&self) -> String;
}
