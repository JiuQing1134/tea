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
