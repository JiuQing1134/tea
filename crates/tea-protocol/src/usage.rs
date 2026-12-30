use serde::{Deserialize, Serialize};

/// Normalized provider token usage. The input fields are always disjoint:
/// `input_tokens + cache_read_tokens + cache_creation_tokens` equals the total
/// prompt token count. Providers whose wire format reports an inclusive prompt
/// total (OpenAI/DeepSeek) subtract cached tokens during parsing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
}

impl Usage {
    pub fn total_input(&self) -> u64 {
        self.input_tokens.saturating_add(self.cache_read_tokens).saturating_add(self.cache_creation_tokens)
    }

    /// Merge a later usage report into this one field-by-field, keeping the
    /// larger value per field.
    ///
    /// Providers may split one response's accounting across several usage
    /// events (Anthropic sends prompt/cache counts in `message_start` and the
    /// cumulative `output_tokens` in `message_delta`, with omitted fields
    /// defaulting to 0) or send a single cumulative snapshot (OpenAI/DeepSeek).
    /// Taking the per-field maximum is correct for both shapes: a cumulative
    /// snapshot dominates the default/zero accumulator, and a split report
    /// keeps the non-zero fields from earlier events instead of zeroing them.
    pub fn merge_max(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.max(other.cache_read_tokens);
        self.cache_creation_tokens = self.cache_creation_tokens.max(other.cache_creation_tokens);
    }
}
