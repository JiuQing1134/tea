use crate::provider::*;
use async_trait::async_trait;
use futures_util::stream;
use std::collections::VecDeque;
use std::sync::Mutex;
use tessera_protocol::FinishReason;
use tokio_util::sync::CancellationToken;

/// Scripted provider for deterministic tests (one `Vec<StreamEvent>` per model call).
pub struct MockProvider {
    script: Mutex<VecDeque<Vec<StreamEvent>>>,
    /// Every request received, in order (lets tests assert on the prompt/history).
    requests: Mutex<Vec<ModelRequest>>,
}

impl MockProvider {
    pub fn new(script: Vec<Vec<StreamEvent>>) -> Self {
        Self { script: Mutex::new(script.into()), requests: Mutex::new(Vec::new()) }
    }

    /// Requests captured so far (cloned), in call order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn text(s: impl Into<String>) -> Vec<StreamEvent> {
        vec![StreamEvent::text(s), StreamEvent::finish(FinishReason::Stop)]
    }

    pub fn tool_call(id: &str, name: &str, args: serde_json::Value) -> Vec<StreamEvent> {
        vec![
            StreamEvent::tool_call_done(id, name, args),
            StreamEvent::finish(FinishReason::ToolCalls),
        ]
    }

    /// Tool call accompanied by assistant text (for repeated-output / mixed turn tests).
    pub fn tool_call_with_text(
        id: &str,
        name: &str,
        args: serde_json::Value,
        text: &str,
    ) -> Vec<StreamEvent> {
        vec![
            StreamEvent::text(text),
            StreamEvent::tool_call_done(id, name, args),
            StreamEvent::finish(FinishReason::ToolCalls),
        ]
    }
}

#[async_trait]
impl Provider for MockProvider {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
        if cancel.is_cancelled() {
            return Err(LlmError::Unknown("cancelled".into()));
        }
        self.requests.lock().unwrap().push(req);
        let events = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| MockProvider::text("mock done"));
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }

    fn capabilities(&self, _model: &str) -> ModelCaps {
        crate::caps::mock_caps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn yields_scripted_turns() {
        let p = MockProvider::new(vec![MockProvider::text("first"), MockProvider::text("second")]);
        let req = ModelRequest {
            model: "mock".into(),
            messages: vec![],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
        };
        for expected in ["first", "second"] {
            let mut s = p.stream(req.clone(), CancellationToken::new()).await.unwrap();
            let ev = futures_util::StreamExt::next(&mut s).await.unwrap().unwrap();
            match ev {
                StreamEvent::TextDelta { text } => assert_eq!(text, expected),
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}
