//! What a Claude model accepts in a request, judged by its name.
//!
//! The Messages API has changed from one generation to the next. Newer models
//! answer a token budget for thinking, or a temperature, with an error. Names
//! of other models get the oldest rules, which the providers that imitate this
//! API follow.

use serde_json::{json, Value};

/// A model, as far as requests to it differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Claude {
    line: Line,
    version: (u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Haiku,
    Sonnet,
    /// Opus, and the lines above it.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Thinking {
    /// Within a budget of tokens, when a request asks for it.
    Budget,
    /// As long as the model sees fit, when a request asks for it.
    OnRequest,
    /// As long as the model sees fit, unless a request turns it off.
    Optional,
    /// Always. The effort is the only control.
    Always,
}

/// The settings of a request that depend on the model.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settings {
    pub max_tokens: u32,
    pub thinking: Option<Value>,
    pub effort: Option<&'static str>,
    /// Whether the request may choose a temperature.
    pub temperature: bool,
}

impl Claude {
    /// The model that a name stands for, as in `claude-sonnet-4-5-20250929`,
    /// `claude-3-5-haiku-latest`, `anthropic/claude-opus-4.6` or
    /// `us.anthropic.claude-sonnet-5-v1:0`. `None` for models of others.
    pub(crate) fn named(model: &str) -> Option<Self> {
        let model = model.trim().to_ascii_lowercase();
        let (before, name) = model.split_once("claude-")?;
        if name.is_empty() || before.ends_with(|c: char| c.is_ascii_alphanumeric()) {
            return None;
        }
        let words: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        let line = match () {
            _ if words.contains(&"haiku") => Line::Haiku,
            _ if words.contains(&"sonnet") => Line::Sonnet,
            _ => Line::Other,
        };
        // A date is a number too, but a longer one.
        let number = |word: &&str| word.parse().ok().filter(|_| word.len() <= 2);
        let version = match words.iter().position(|word| number(word).is_some()) {
            Some(at) => (number(&words[at]).unwrap_or(0), words.get(at + 1).and_then(number).unwrap_or(0)),
            // `claude-opus-latest`, or a line that is newer than this code.
            None => (u32::MAX, 0),
        };
        Some(Self { line, version })
    }

    fn thinking(self) -> Thinking {
        match (self.line, self.version) {
            (_, version) if version < (4, 6) => Thinking::Budget,
            (_, version) if version < (5, 0) => Thinking::OnRequest,
            (Line::Sonnet, (5, 0)) | (Line::Haiku, (5, 5)) => Thinking::Optional,
            // Opus 5 and Sonnet 5.5 can be stopped from thinking too. But then
            // Opus writes tool calls into its answer, and Sonnet wants a
            // setting of its own that no other model knows.
            _ => Thinking::Always,
        }
    }

    pub(crate) fn context_window(self) -> u64 {
        if self.version < (4, 6) {
            200_000
        } else {
            1_000_000
        }
    }

    /// The name of an effort for this model.
    fn effort(self, effort: &str) -> &'static str {
        match effort {
            "minimal" | "low" => "low",
            "medium" => "medium",
            "xhigh" if self.version >= (4, 7) => "xhigh",
            "max" | "ultra" | "ultrahigh" | "ultra-high" | "ultra_high" => "max",
            // `xhigh` before it existed, and the levels of other providers.
            _ => "high",
        }
    }
}

/// What a request asks for, without the words that stand for the default.
fn requested(effort: Option<&str>) -> Option<String> {
    effort.map(|effort| effort.trim().to_ascii_lowercase()).filter(|effort| !matches!(effort.as_str(), "" | "default" | "auto"))
}

fn is_off(effort: Option<&str>) -> bool {
    matches!(effort, Some("off" | "none"))
}

/// The thinking budget for an effort, and a limit that leaves room for an answer.
fn budget(effort: &str) -> (u32, u32) {
    match effort {
        "minimal" | "low" => (1_024, 8_192),
        "medium" => (4_096, 8_192),
        "xhigh" => (16_384, 20_480),
        "max" => (32_768, 36_864),
        "ultra" | "ultrahigh" | "ultra-high" | "ultra_high" => (49_152, 53_248),
        // A level that only another provider knows is not ignored silently.
        _ => (8_192, 12_288),
    }
}

/// The `max_tokens` of a request that does not name a limit. The input and this
/// must fit into the context window together.
pub fn default_max_tokens(model: &str, effort: Option<&str>) -> u32 {
    let effort = requested(effort);
    match Claude::named(model).filter(|claude| claude.thinking() != Thinking::Budget) {
        // Thinking counts too, and nobody knows how long it takes.
        Some(claude) if claude.version >= (4, 7) && effort.as_deref().is_some_and(|effort| matches!(claude.effort(effort), "xhigh" | "max")) => 128_000,
        Some(_) => 64_000,
        None => effort.filter(|effort| !is_off(Some(effort))).map_or(8_192, |effort| budget(&effort).1),
    }
}

/// The effort for a question beside the conversation, whose answer is short and
/// wanted soon. Models that would think about it at length are told not to.
pub fn effort_for_short_answer(model: &str, effort: Option<String>) -> Option<String> {
    match Claude::named(model).map(Claude::thinking) {
        None => effort,
        Some(Thinking::Budget | Thinking::OnRequest) => None,
        Some(Thinking::Optional | Thinking::Always) => Some("low".to_string()),
    }
}

/// The limit for an answer of at most `answer` tokens. What the model thinks
/// before it answers counts too.
pub fn max_tokens_for_answer(model: &str, effort: Option<&str>, answer: u32) -> u32 {
    let effort = requested(effort);
    let asked = effort.is_some() && !is_off(effort.as_deref());
    let thinks = match Claude::named(model).map(Claude::thinking) {
        None => false,
        Some(Thinking::Budget | Thinking::OnRequest) => asked,
        Some(Thinking::Optional) => !is_off(effort.as_deref()),
        Some(Thinking::Always) => true,
    };
    answer.saturating_add(if thinks { 16_000 } else { 0 })
}

pub(crate) fn settings(model: &str, effort: Option<&str>, max_output_tokens: Option<u32>) -> Settings {
    let max_tokens = max_output_tokens.unwrap_or_else(|| default_max_tokens(model, effort));
    let effort = requested(effort);
    let off = is_off(effort.as_deref());
    let claude = Claude::named(model);
    let way = claude.map_or(Thinking::Budget, Claude::thinking);
    let disabled = || Some(json!({"type": "disabled"}));
    let Some(claude) = claude.filter(|_| way != Thinking::Budget) else {
        let budget =
            effort
                .filter(|_| !off)
                .map(|effort| budget(&effort).0)
                .map(|budget| if budget > 4_096 { budget.min(max_tokens.saturating_sub(1)) } else { budget });
        let thinking = match budget.filter(|budget| max_tokens > 1_024 && max_tokens > *budget) {
            Some(budget) => Some(json!({"type": "enabled", "budget_tokens": budget})),
            None if off => disabled(),
            None => None,
        };
        // Only a model that answers right away can be told how to choose.
        let temperature = !thinking.as_ref().is_some_and(|thinking| thinking["type"] == "enabled");
        return Settings { max_tokens, thinking, effort: None, temperature };
    };
    let thinking = match (way, effort.as_deref()) {
        (Thinking::OnRequest, None) => None,
        (Thinking::OnRequest | Thinking::Optional, _) if off => disabled(),
        // The thinking that could not be turned off is not worth showing.
        (_, _) if off => Some(json!({"type": "adaptive"})),
        // Since 4.7, the text of the thinking is left out without `display`.
        _ if claude.version >= (4, 7) => Some(json!({"type": "adaptive", "display": "summarized"})),
        _ => Some(json!({"type": "adaptive"})),
    };
    let effort = match effort.as_deref() {
        Some(_) if off => (way == Thinking::Always).then_some("low"),
        asked => asked.map(|effort| claude.effort(effort)),
    };
    let temperature = claude.version < (4, 7) && !thinking.as_ref().is_some_and(|thinking| thinking["type"] == "adaptive");
    Settings { max_tokens, thinking, effort, temperature }
}

/// Whether the API wants a turn that goes on after tool results to start with
/// the thinking that it began with.
pub(crate) fn turn_starts_with_thinking(model: &str) -> bool {
    Claude::named(model).is_some_and(|claude| claude.thinking() == Thinking::Budget)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_recognized_by_its_name() {
        use Line::{Haiku, Other, Sonnet};
        for (name, line, version) in [
            ("claude-sonnet-5-6", Sonnet, (5, 6)),
            ("claude-sonnet-5", Sonnet, (5, 0)),
            ("claude-opus-4-1-20250805", Other, (4, 1)),
            ("claude-opus-4-20250514", Other, (4, 0)),
            ("claude-3-5-haiku-latest", Haiku, (3, 5)),
            ("claude-3-opus-20240229", Other, (3, 0)),
            ("claude-2.1", Other, (2, 1)),
            ("Claude-Haiku-4-5@20251001", Haiku, (4, 5)),
            ("anthropic/claude-opus-4.6", Other, (4, 6)),
            ("us.anthropic.claude-sonnet-5-v1:0", Sonnet, (5, 0)),
            ("global.anthropic.claude-sonnet-4-5-20250929-v1:0", Sonnet, (4, 5)),
            ("claude-opus-5-6[1m]", Other, (5, 6)),
            ("claude-fable-5-2", Other, (5, 2)),
            ("claude-sonnet-4-5-thinking", Sonnet, (4, 5)),
            ("claude-opus-latest", Other, (u32::MAX, 0)),
        ] {
            assert_eq!(Claude::named(name), Some(Claude { line, version }), "{name}");
        }
        for name in ["deepseek-v4-pro", "claude-", "claude", "notclaude-opus-4-6", "glm-5.3", ""] {
            assert_eq!(Claude::named(name), None, "{name}");
        }
    }

    /// From <https://platform.claude.com/docs/en/build-with-claude/thinking/reference/configuration>.
    #[test]
    fn every_generation_gets_the_settings_that_it_accepts() {
        let adaptive = || Some(json!({"type": "adaptive"}));
        let shown = || Some(json!({"type": "adaptive", "display": "summarized"}));
        let disabled = || Some(json!({"type": "disabled"}));
        let budget = |tokens: u32| Some(json!({"type": "enabled", "budget_tokens": tokens}));
        for (model, effort, thinking, sent_effort, temperature, max_tokens) in [
            ("claude-haiku-4-5", None, None, None, true, 8_192),
            ("claude-haiku-4-5", Some("off"), disabled(), None, true, 8_192),
            ("claude-haiku-4-5", Some("high"), budget(8_192), None, false, 12_288),
            ("claude-opus-4-6", None, None, None, true, 64_000),
            ("claude-opus-4-6", Some("off"), disabled(), None, true, 64_000),
            ("claude-opus-4-6", Some("xhigh"), adaptive(), Some("high"), false, 64_000),
            ("claude-sonnet-4-6", Some("max"), adaptive(), Some("max"), false, 64_000),
            ("claude-opus-4-8", None, None, None, false, 64_000),
            ("claude-opus-4-8", Some("medium"), shown(), Some("medium"), false, 64_000),
            ("claude-opus-4-7", Some("xhigh"), shown(), Some("xhigh"), false, 128_000),
            ("claude-opus-5", None, shown(), None, false, 64_000),
            ("claude-opus-5", Some("off"), adaptive(), Some("low"), false, 64_000),
            ("claude-sonnet-5", None, shown(), None, false, 64_000),
            ("claude-sonnet-5", Some("off"), disabled(), None, false, 64_000),
            ("claude-haiku-5-5", Some("none"), disabled(), None, false, 64_000),
            ("claude-sonnet-5-5", Some("off"), adaptive(), Some("low"), false, 64_000),
            ("claude-sonnet-5-6", None, shown(), None, false, 64_000),
            ("claude-sonnet-5-6", Some("off"), adaptive(), Some("low"), false, 64_000),
            ("claude-opus-5-6", Some("minimal"), shown(), Some("low"), false, 64_000),
            ("claude-opus-5-6", Some("ultra"), shown(), Some("max"), false, 128_000),
            ("claude-fable-5-2", Some("tier_2"), shown(), Some("high"), false, 64_000),
            ("claude-something-new", Some(" Default "), shown(), None, false, 64_000),
            // Not a Claude model.
            ("glm-5.3", Some("low"), budget(1_024), None, false, 8_192),
            ("glm-5.3", None, None, None, true, 8_192),
        ] {
            let expected = Settings { max_tokens, thinking, effort: sent_effort, temperature };
            assert_eq!(settings(model, effort, None), expected, "{model}, {effort:?}");
        }
        assert_eq!(settings("claude-opus-5-6", None, Some(500)).max_tokens, 500, "a limit that is set counts");
    }

    #[test]
    fn a_short_answer_leaves_room_to_think() {
        for (model, effort, limit) in [
            ("claude-sonnet-5-6", None, 18_048),
            ("claude-sonnet-5-6", Some("off"), 18_048),
            ("claude-sonnet-5", Some("off"), 2_048),
            ("claude-opus-4-8", None, 2_048),
            ("claude-opus-4-8", Some("high"), 18_048),
            ("claude-haiku-4-5", Some("auto"), 2_048),
            ("claude-haiku-4-5", Some("high"), 18_048),
            ("deepseek-v4-pro", Some("high"), 2_048),
        ] {
            assert_eq!(max_tokens_for_answer(model, effort, 2_048), limit, "{model}, {effort:?}");
        }
    }

    #[test]
    fn a_short_answer_is_not_thought_about_at_length() {
        for (model, effort) in [("claude-sonnet-5-6", Some("low")), ("claude-opus-4-8", None), ("claude-haiku-4-5", None), ("deepseek-v4-pro", Some("high"))] {
            assert_eq!(effort_for_short_answer(model, Some("high".into())).as_deref(), effort, "{model}");
        }
    }
}
