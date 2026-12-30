use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One tool invocation extracted from a model response.
///
/// `arguments` is the parsed JSON value when the provider sent valid JSON.
/// If streaming produced malformed or truncated JSON, it falls back to a JSON
/// string containing the raw accumulated argument text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Token usage reported by the provider. Cache counters stay separate from
/// `input_tokens`; providers that do not report a cache write leave it at zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

/// Provider-normalized view of a response's text, reasoning, tool calls,
/// finish reason, and usage. Unknown or opaque bodies leave every field at its
/// default value while the raw body stays available in
/// [`CapturedExchange::response_body`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResponseSummary {
    pub text: String,
    pub reasoning: Option<String>,
    pub reasoning_signature: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub usage: Option<TokenUsage>,
}

/// Everything the capture proxy recorded for one forwarded HTTP exchange.
///
/// Header values for sensitive names (`authorization`, `x-api-key`, `api-key`,
/// `cookie`, `proxy-authorization`, `set-cookie`) are replaced with `***`
/// before the exchange is handed to the sink. Bodies are not redacted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapturedExchange {
    /// Wall-clock capture time in Unix milliseconds.
    pub ts_ms: u64,
    /// Configured route name that matched the request.
    pub route: String,
    /// HTTP method as sent by the client.
    pub method: String,
    /// Original client request target, including the route prefix and query.
    pub path: String,
    /// Full upstream URL the proxy forwarded to.
    pub upstream_url: String,
    /// Total handling time in milliseconds.
    pub elapsed_ms: u64,
    /// Request headers with sensitive values masked.
    pub request_headers: Vec<(String, String)>,
    /// Raw request body decoded as UTF-8 (lossy if invalid).
    pub request_body: String,
    /// Parsed request JSON, when the body is valid JSON.
    pub request_json: Option<Value>,
    /// Upstream response status; `0` when the upstream request failed before
    /// any status was received.
    pub status: u16,
    /// Response headers with sensitive values masked.
    pub response_headers: Vec<(String, String)>,
    /// Full response body text (lossy UTF-8); raw SSE text for streams.
    pub response_body: String,
    /// Parsed response JSON for non-stream JSON responses.
    pub response_json: Option<Value>,
    /// One of `anthropic`, `openai-responses`, `openai-chat`, or `other`.
    pub provider_kind: String,
    /// Summary parsed from the response body.
    pub summary: ResponseSummary,
    /// True when the client disconnected before the full response was relayed.
    pub truncated: bool,
    /// Upstream/transport failure, if any.
    pub error: Option<String>,
}
