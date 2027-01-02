//! Token estimation.
//!
//! Deliberately conservative and dependency-free: English/ASCII ≈ 4 chars per
//! token, CJK/non-ASCII ≈ 1 token per char. The meter keeps a correction factor
//! learned from provider-reported `input_tokens` (same idea as mistral-vibe
//! `EstimateCorrection`), so budgets converge to the real tokenizer without
//! bundling one.

use tea_protocol::{Block, Message, ToolSpec};

pub const MESSAGE_OVERHEAD_TOKENS: u64 = 4;
pub const TOOL_CALL_OVERHEAD_TOKENS: u64 = 8;
pub const TOOL_RESULT_OVERHEAD_TOKENS: u64 = 8;
/// Flat estimate for one inline image block (provider image tokenization varies widely).
pub const IMAGE_TOKENS: u64 = 800;

pub fn estimate_text_tokens(s: &str) -> u64 {
    let mut ascii = 0u64;
    let mut non_ascii = 0u64;
    for ch in s.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    ascii.div_ceil(4) + non_ascii
}

pub fn estimate_block_tokens(b: &Block) -> u64 {
    match b {
        Block::Text { text } => estimate_text_tokens(text),
        Block::Reasoning { text, signature } => estimate_text_tokens(text) + signature.as_deref().map(estimate_text_tokens).unwrap_or(0) + 4,
        Block::RedactedReasoning { data } => estimate_text_tokens(data) + 4,
        Block::ToolCall { name, arguments, .. } => estimate_text_tokens(name) + estimate_text_tokens(&arguments.to_string()) + TOOL_CALL_OVERHEAD_TOKENS,
        Block::ToolResult { content, .. } => content.iter().map(estimate_block_tokens).sum::<u64>() + TOOL_RESULT_OVERHEAD_TOKENS,
        Block::Image { .. } => IMAGE_TOKENS,
    }
}

pub fn estimate_message_tokens(m: &Message) -> u64 {
    MESSAGE_OVERHEAD_TOKENS + m.content.iter().map(estimate_block_tokens).sum::<u64>()
}

pub fn estimate_messages_tokens(messages: &[Message]) -> u64 {
    messages.iter().map(estimate_message_tokens).sum()
}

pub fn estimate_tool_specs_tokens(specs: &[ToolSpec]) -> u64 {
    specs
        .iter()
        .map(|s| {
            let raw = serde_json::json!({
                "name": s.name,
                "description": s.description,
                "parameters": s.schema,
            })
            .to_string();
            estimate_text_tokens(&raw) + 8
        })
        .sum()
}

/// Usable input budget: context window minus output reservation and safety margin.
pub fn input_budget(context_window: u64, max_output_tokens: u64, safety_tokens: u64) -> u64 {
    context_window.saturating_sub(max_output_tokens).saturating_sub(safety_tokens)
}

/// Token meter with a correction factor learned from reported usage.
#[derive(Debug, Clone, Copy)]
pub struct TokenMeter {
    correction: f64,
}

impl Default for TokenMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenMeter {
    pub fn new() -> Self {
        Self { correction: 1.0 }
    }

    pub fn correction(&self) -> f64 {
        self.correction
    }

    pub fn estimate(&self, messages: &[Message]) -> u64 {
        self.estimate_prompt(messages, 0)
    }

    /// Apply one correction to the same total that the provider bills.
    pub fn estimate_prompt(&self, messages: &[Message], tools_tokens: u64) -> u64 {
        let raw = estimate_messages_tokens(messages).saturating_add(tools_tokens);
        (raw as f64 * self.correction).ceil() as u64
    }

    /// Calibrate against the provider-reported total prompt input. Providers
    /// normalize uncached/cache-read/cache-creation fields to be disjoint, so
    /// `Usage::total_input()` equals the real prompt token count. Smooths with
    /// an EWMA to avoid single-sample noise.
    pub fn observe(&mut self, estimated: u64, reported_input: u64) {
        if estimated == 0 || reported_input == 0 {
            return;
        }
        // `estimated` already includes the previous correction. Update by
        // the residual ratio rather than treating it as an absolute scale.
        let ratio = (self.correction * reported_input as f64 / estimated as f64).clamp(0.25, 4.0);
        self.correction = (self.correction * 0.5 + ratio * 0.5).clamp(0.25, 4.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::Message;

    #[test]
    fn text_estimate_basic() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        assert_eq!(estimate_text_tokens("abcde"), 2);
        assert_eq!(estimate_text_tokens("你好"), 2);
        assert_eq!(estimate_text_tokens("hi你好"), 3);
    }

    #[test]
    fn repeated_estimates_converge_including_tool_schemas() {
        let messages = [Message::user("x".repeat(39984))];
        for reported in [5000u64, 20000] {
            let mut meter = TokenMeter::new();
            for _ in 0..20 {
                meter.observe(meter.estimate_prompt(&messages, 1000), reported);
            }
            assert!(meter.estimate_prompt(&messages, 1000).abs_diff(reported) <= 2);
        }
    }

    #[test]
    fn message_and_meter() {
        let msgs = vec![Message::system("you are helpful"), Message::user("hello world")];
        let raw = estimate_messages_tokens(&msgs);
        assert!(raw >= 12);
        let mut meter = TokenMeter::new();
        assert_eq!(meter.estimate(&msgs), raw);
        meter.observe(raw, raw * 2);
        let after = meter.estimate(&msgs);
        assert!(after > raw && after <= raw * 2);
        // out-of-range reports are clamped
        meter.observe(raw, u64::MAX / 4);
        assert!(meter.correction() <= 4.0);
        assert!(meter.correction() >= 0.25);
    }

    #[test]
    fn budget_math() {
        assert_eq!(input_budget(128_000, 8_000, 4_000), 116_000);
        assert_eq!(input_budget(100, 200, 0), 0);
    }
}
