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
        self.input_tokens + self.cache_read_tokens + self.cache_creation_tokens
    }
}
