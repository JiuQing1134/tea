use crate::provider::ModelCaps;

/// DeepSeek is Tessera's primary adapted provider (OpenAI-compatible wire).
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

/// Anthropic Messages wire (Claude Code uses the same API).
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
