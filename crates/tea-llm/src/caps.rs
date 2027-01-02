use crate::claude::Claude;
use crate::provider::ModelCaps;

/// DeepSeek is Tea's primary adapted provider (OpenAI-compatible wire).
pub fn deepseek_caps() -> ModelCaps {
    ModelCaps {
        wire: "openai-compatible".into(),
        context_window: Some(128_000),
        max_output: Some(8_192),
        supports_tools: true,
        parallel_tool_calls: true,
        reasoning_replay: true,
        cache_breakpoints: false,
        cache_min_tokens: Some(64),
    }
}

/// Anthropic Messages wire.
pub fn anthropic_caps() -> ModelCaps {
    ModelCaps {
        wire: "anthropic-messages".into(),
        context_window: Some(200_000),
        max_output: Some(8_192),
        supports_tools: true,
        parallel_tool_calls: true,
        reasoning_replay: true,
        cache_breakpoints: true,
        cache_min_tokens: Some(1024),
    }
}

/// Generic OpenAI-compatible model (GPT etc.): parse generically, no vendor tuning.
pub fn generic_openai_caps() -> ModelCaps {
    ModelCaps {
        wire: "openai-compatible".into(),
        context_window: None,
        max_output: None,
        supports_tools: true,
        parallel_tool_calls: true,
        reasoning_replay: false,
        cache_breakpoints: false,
        cache_min_tokens: Some(1024),
    }
}

/// Capabilities for an OpenAI-compatible wire model id: DeepSeek models get the
/// DeepSeek profile (including `reasoning_replay`, needed for thinking mode with
/// tool calls); every other compatible model gets the generic profile.
pub fn openai_compat_caps(model: &str) -> ModelCaps {
    if model.starts_with("deepseek") {
        deepseek_caps()
    } else {
        generic_openai_caps()
    }
}

/// Default context window known from the model id alone (no provider call):
/// DeepSeek models share the DeepSeek profile's 128k window; Claude models take
/// a million tokens since 4.6, and 200k before; the scripted mock models use a
/// small synthetic 32k window so proactive compaction can be exercised;
/// unknown models return `None` (caller falls back to provider capabilities,
/// then to no proactive budget).
pub fn context_window_for_model(model: &str) -> Option<u64> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return None;
    }
    if m == "mock" || m.starts_with("mock-") {
        return Some(32_000);
    }
    if m.starts_with("deepseek") {
        return openai_compat_caps(&m).context_window;
    }
    Claude::named(&m).map(Claude::context_window)
}

/// Scripted mock provider used by tests: no vendor tuning.
pub fn mock_caps() -> ModelCaps {
    ModelCaps {
        wire: "mock".into(),
        context_window: None,
        max_output: None,
        supports_tools: true,
        parallel_tool_calls: true,
        reasoning_replay: false,
        cache_breakpoints: false,
        cache_min_tokens: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_id_selects_profile() {
        assert!(openai_compat_caps("deepseek-chat").reasoning_replay);
        assert!(openai_compat_caps("deepseek-reasoner").reasoning_replay);
        assert_eq!(openai_compat_caps("deepseek-chat").context_window, Some(128_000));
        assert!(!openai_compat_caps("gpt-4o").reasoning_replay);
        assert!(!mock_caps().reasoning_replay);
        assert!(anthropic_caps().cache_breakpoints);
    }

    #[test]
    fn model_default_context_windows() {
        assert_eq!(context_window_for_model("deepseek-flash"), Some(128_000));
        assert_eq!(context_window_for_model("deepseek-v4-pro"), Some(128_000));
        assert_eq!(context_window_for_model("deepseek-v4.1-flash"), Some(128_000));
        assert_eq!(context_window_for_model("deepseek-v4.1-flash-thinking"), Some(128_000));
        assert_eq!(context_window_for_model("mock"), Some(32_000));
        assert_eq!(context_window_for_model("mock-agent"), Some(32_000));
        assert_eq!(context_window_for_model("claude-sonnet-5-6"), Some(1_000_000));
        assert_eq!(context_window_for_model("anthropic/claude-haiku-4.5"), Some(200_000));
        assert_eq!(context_window_for_model("mystery-model"), None);
        assert_eq!(context_window_for_model(""), None);
    }
}
