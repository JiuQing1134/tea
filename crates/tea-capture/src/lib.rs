//! Local loopback HTTP capture proxy for Tea's Agent Trace feature.
//!
//! Point externally-spawned coding agents at a per-route loopback URL
//! (`http://127.0.0.1:<port>/<route-prefix>`); the proxy forwards each request
//! over HTTP(S) to the configured upstream, streams the response back
//! incrementally, and emits a [`CapturedExchange`] with the full wire request,
//! the full response body, and a provider-aware [`ResponseSummary`].
//!
//! Sensitive headers are masked before capture, but request and response
//! bodies are stored verbatim (including system prompts and tool definitions).
//! Captured output is meant for a local, user-private trace store.

mod http;
pub mod proxy;
pub mod sink;
pub mod sse;
pub mod summary;
pub mod types;

pub use proxy::{start, ProxyConfig, ProxyHandle, Route};
pub use sink::{channel_sink, jsonl_sink, ExchangeSink, JsonlSink};
pub use summary::{detect_provider_kind, is_event_stream, summarize};
pub use types::{CapturedExchange, ResponseSummary, TokenUsage, ToolCall};
