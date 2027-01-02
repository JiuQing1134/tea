use async_trait::async_trait;
use futures_util::Stream;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tea_llm::provider::{EventStream, LlmError, ModelCaps, ModelRequest, Provider, StreamEvent};
use tea_protocol::Usage;
use tokio_util::sync::CancellationToken;

/// Auxiliary roles consume plain text only. Never interpret a truncated
/// response as a complete verdict, plan or checkpoint.
pub(crate) fn check_text_completion(role: &str, reason: Option<tea_protocol::FinishReason>) -> Result<(), String> {
    match reason {
        Some(tea_protocol::FinishReason::Stop) | None => Ok(()),
        Some(other) => Err(format!("{role} response incomplete: {other:?}")),
    }
}

/// Shared, owned usage observer for auxiliary model roles. Using `Arc` avoids
/// borrowed trait-object HRTB/`'static` friction across `async_trait` boundaries.
pub type UsageCallback = Arc<dyn Fn(&Usage) + Send + Sync>;

/// Merges provider usage events per field (`Usage::merge_max`) and delivers
/// **at most one** callback report on flush/drop. Providers like Anthropic emit
/// prompt usage in `message_start` and cumulative output usage in
/// `message_delta`; emitting per event would double-count model requests and
/// overwrite earlier input fields. Drop still fires when an outer timeout or
/// `tokio::select!` cancels the in-flight future, preserving partial usage.
pub(crate) struct UsageAccumulator {
    merged: Usage,
    seen: bool,
    emitted: bool,
    hook: Option<UsageCallback>,
}

impl UsageAccumulator {
    pub(crate) fn new(hook: Option<UsageCallback>) -> Self {
        Self { merged: Usage::default(), seen: false, emitted: false, hook }
    }

    pub(crate) fn observe(&mut self, usage: &Usage) {
        self.merged.merge_max(usage);
        self.seen = true;
    }

    pub(crate) fn flush(&mut self) {
        if self.seen && !self.emitted {
            self.emitted = true;
            if let Some(hook) = self.hook.take() {
                hook(&self.merged);
            }
        }
    }
}

impl Drop for UsageAccumulator {
    fn drop(&mut self) {
        self.flush();
    }
}

struct MeteredEventStream {
    inner: EventStream,
    meter: UsageAccumulator,
}

impl Stream for MeteredEventStream {
    type Item = Result<StreamEvent, LlmError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(item)) => {
                if let Ok(StreamEvent::Usage { usage }) = &item {
                    this.meter.observe(usage);
                }
                Poll::Ready(Some(item))
            }
            Poll::Ready(None) => {
                this.meter.flush();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Opt-in decorator that observes provider usage per model request without
/// changing stream items. Split usage events are merged and delivered once at
/// stream completion (or when the stream/future is dropped early). Wrapping a
/// provider whose caller already records `usage/reported` would double-emit
/// events, so callers choose explicitly where metering lives.
pub struct MeteredProvider {
    inner: Arc<dyn Provider>,
    on_usage: UsageCallback,
}

impl MeteredProvider {
    pub fn new(inner: Arc<dyn Provider>, on_usage: UsageCallback) -> Self {
        Self { inner, on_usage }
    }
}

#[async_trait]
impl Provider for MeteredProvider {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
        let inner = self.inner.stream(req, cancel).await?;
        Ok(Box::pin(MeteredEventStream { inner, meter: UsageAccumulator::new(Some(self.on_usage.clone())) }))
    }

    fn capabilities(&self, model: &str) -> ModelCaps {
        self.inner.capabilities(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::sync::Mutex;
    use tea_llm::mock::MockProvider;
    use tea_protocol::FinishReason;

    fn u(input: u64, output: u64) -> Usage {
        Usage { input_tokens: input, output_tokens: output, cache_read_tokens: 3, cache_creation_tokens: 1 }
    }

    fn request() -> ModelRequest {
        ModelRequest { model: "mock".into(), messages: Vec::new(), tools: Vec::new(), max_output_tokens: None, temperature: None, reasoning_effort: None }
    }

    #[tokio::test]
    async fn metered_provider_merges_split_usage_once_per_completed_request() {
        let inner = Arc::new(MockProvider::new(vec![
            vec![StreamEvent::Usage { usage: u(12, 0) }, StreamEvent::Usage { usage: u(0, 7) }, StreamEvent::finish(FinishReason::Stop)],
            vec![StreamEvent::Usage { usage: u(5, 2) }, StreamEvent::finish(FinishReason::Stop)],
        ]));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let provider = MeteredProvider::new(inner, Arc::new(move |usage: &Usage| sink.lock().unwrap().push(usage.clone())));
        for _ in 0..2 {
            let mut stream = provider.stream(request(), CancellationToken::new()).await.unwrap();
            while stream.next().await.is_some() {}
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "one callback per model request, not per Usage event: {seen:?}");
        assert_eq!(seen[0], Usage { input_tokens: 12, output_tokens: 7, cache_read_tokens: 3, cache_creation_tokens: 1 });
        assert_eq!(seen[1], u(5, 2));
    }

    #[tokio::test]
    async fn metered_provider_drop_mid_stream_reports_observed_partial_usage_once() {
        let inner = Arc::new(MockProvider::new(vec![vec![
            StreamEvent::Usage { usage: u(9, 0) },
            StreamEvent::text("partial answer"),
            StreamEvent::Usage { usage: u(0, 4) },
        ]]));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let provider = MeteredProvider::new(inner, Arc::new(move |usage: &Usage| sink.lock().unwrap().push(usage.clone())));
        {
            let mut stream = provider.stream(request(), CancellationToken::new()).await.unwrap();
            let _ = stream.next().await;
            let _ = stream.next().await;
            // Drop before the second Usage event is polled.
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.as_slice(), &[u(9, 0)], "partial usage flushed exactly once on stream drop");
    }
}
