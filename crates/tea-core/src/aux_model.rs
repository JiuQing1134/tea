//! A question to a model beside the conversation: for a plan, a verdict or a
//! summary. It has no tools, and the answer is a short text.

use crate::trace::{CallRole, TraceResponse, TraceSource, TraceTarget};
use crate::usage::{check_text_completion, UsageAccumulator, UsageCallback};
use futures_util::StreamExt;
use std::time::Duration;
use tea_llm::provider::{ModelRequest, Provider, StreamEvent};
use tea_llm::{claude, Reply};
use tea_protocol::Message;
use tokio_util::sync::CancellationToken;

pub(crate) struct Question<'a> {
    /// Who asks, for the error messages.
    pub who: &'static str,
    pub model: &'a str,
    pub messages: Vec<Message>,
    pub temperature: f32,
    pub effort: Option<String>,
    /// The longest answer. What the model thinks before it comes on top.
    pub max_tokens: Option<u32>,
    pub trace: Option<(&'a TraceTarget, CallRole, &'a str)>,
    pub on_usage: Option<UsageCallback>,
}

impl Question<'_> {
    /// Giving up after the time limit leaves `cancel` alone: it belongs to the
    /// turn, which goes on without the answer.
    pub(crate) async fn ask_within(self, limit: Duration, provider: &dyn Provider, cancel: &CancellationToken) -> Result<String, String> {
        let who = self.who;
        tokio::time::timeout(limit, self.ask(provider, cancel)).await.unwrap_or_else(|_| Err(format!("{who} timed out after {:.1}s", limit.as_secs_f32())))
    }

    pub(crate) async fn ask(self, provider: &dyn Provider, cancel: &CancellationToken) -> Result<String, String> {
        let Self { who, model, messages, temperature, effort, max_tokens, trace, on_usage } = self;
        let effort = claude::effort_for_short_answer(model, effort);
        let request = ModelRequest {
            model: model.to_string(),
            messages,
            tools: Vec::new(),
            max_output_tokens: max_tokens.map(|limit| claude::max_tokens_for_answer(model, effort.as_deref(), limit)),
            temperature: Some(temperature),
            reasoning_effort: effort,
        };
        let mut meter = UsageAccumulator::new(on_usage);
        let mut stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(format!("{who} cancelled")),
            stream = provider.stream(request.clone(), cancel.clone()) => stream.map_err(|e| format!("{who} call failed: {e}"))?,
        };
        let mut reply = Reply::default();
        loop {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(format!("{who} cancelled")),
                event = stream.next() => event,
            };
            match event {
                Some(Ok(event)) => {
                    if let StreamEvent::Usage { usage } = &event {
                        meter.observe(usage);
                    }
                    reply.add(event);
                }
                Some(Err(e)) => return Err(format!("{who} stream failed: {e}")),
                None => break,
            }
        }
        if let Some((target, role, input)) = trace {
            crate::trace::record_if_enabled(Some(target), TraceSource::Tea, role, None, Some(input), &request, &TraceResponse::from(&reply));
        }
        check_text_completion(who, reply.finish_reason)?;
        Ok(reply.text())
    }
}

/// Ask the model for a short session title after the first turn: one line, at most a few
/// words / 20 Chinese characters, without quotes or trailing punctuation. Hosts store the
/// result as a `session/titled` event so the chat UI can show it instead of the raw id.
pub async fn generate_session_title(provider: &dyn Provider, model: &str, user: &str, reply: &str) -> Result<String, String> {
    const PROMPT: &str = "You name conversations. Reply with ONLY a short title for the user's task: at most 6 words (at most 20 characters in Chinese). No quotes, no trailing punctuation, no explanation.";
    const LIMIT: Duration = Duration::from_secs(15);
    let user: String = user.chars().take(800).collect();
    let reply: String = reply.chars().take(1200).collect();
    let messages = vec![Message::system(PROMPT), Message::user(format!("USER REQUEST:\n{user}\n\nASSISTANT REPLY:\n{reply}\n\nWrite the title now."))];
    let question = Question { who: "session titler", model, messages, temperature: 0.3, effort: None, max_tokens: Some(32), trace: None, on_usage: None };
    let cancel = CancellationToken::new();
    let raw = question.ask_within(LIMIT, provider, &cancel).await?;
    clean_title(&raw).ok_or_else(|| "empty session title".to_string())
}

/// Normalize a model-written title: first non-empty line, without a `Title:` prefix,
/// surrounding quotes or trailing punctuation, capped at 40 characters.
fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.strip_prefix("Title:").or_else(|| line.strip_prefix("title:")).unwrap_or(line).trim();
    let cut = |c: char| {
        c.is_whitespace()
            || matches!(c, '"' | '\'' | '“' | '”' | '「' | '」' | '《' | '》' | '`' | '*' | '#' | '。' | '.' | '!' | '！' | '?' | '？' | ':' | '：')
    };
    let line = line.trim_matches(cut);
    let t: String = line.chars().take(40).collect();
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::clean_title;

    #[test]
    fn title_is_cleaned_to_one_short_line() {
        assert_eq!(clean_title("Title: \"Fix login bug\".\nmore"), Some("Fix login bug".into()));
        assert_eq!(clean_title("\n  「修复登录问题」  \n"), Some("修复登录问题".into()));
        assert_eq!(clean_title("   "), None);
        assert_eq!(clean_title("**Session title**"), Some("Session title".into()));
    }
}
