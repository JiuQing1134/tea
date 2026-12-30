use async_trait::async_trait;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use tea_protocol::{FinishReason, Message, ToolSpec, Usage};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, LlmError>> + Send>>;

/// Canonical stream events (provider streams are normalized to these).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    TextDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    /// Opaque provider signature for the current reasoning/thinking block
    /// (Anthropic `signature_delta`); replayed on the next request.
    ReasoningSignature {
        signature: String,
    },
    ToolCallStart {
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        id: String,
        delta: String,
    },
    ToolCallDone {
        id: String,
        name: String,
        arguments: serde_json::Value,
    },
    Usage {
        usage: Usage,
    },
    Finish {
        reason: FinishReason,
        raw: Option<String>,
    },
}

impl StreamEvent {
    pub fn text(s: impl Into<String>) -> Self {
        StreamEvent::TextDelta { text: s.into() }
    }
    pub fn tool_call_done(id: impl Into<String>, name: impl Into<String>, arguments: serde_json::Value) -> Self {
        StreamEvent::ToolCallDone { id: id.into(), name: name.into(), arguments }
    }
    pub fn finish(reason: FinishReason) -> Self {
        StreamEvent::Finish { reason, raw: None }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelCaps {
    pub wire: String,
    pub context_window: Option<u64>,
    pub max_output: Option<u64>,
    pub supports_tools: bool,
    pub parallel_tool_calls: bool,
    pub reasoning_replay: bool,
    pub cache_breakpoints: bool,
    pub cache_min_tokens: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
    /// Reasoning-effort level requested for this call after normalization:
    /// `None` (provider default), `"off"`, `"minimal" | "low" | "medium" |
    /// "high" | "xhigh" | "max" | "ultra" | "ultrahigh"`, or any provider-
    /// specific custom level accepted by [`normalize_reasoning_effort`].
    pub reasoning_effort: Option<String>,
}

/// Canonical reasoning-effort validator shared by the CLI, RPC server, sidecar
/// argv builder, and provider adapters. See
/// [`tea_config::normalize_reasoning_effort`] for the accepted forms.
pub use tea_config::normalize_reasoning_effort;

#[derive(Debug, Error, Clone)]
pub enum LlmError {
    #[error("rate limited: {0}")]
    RateLimit(String),
    #[error("auth error: {0}")]
    Auth(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("context overflow: {0}")]
    ContextOverflow(String),
    #[error("server error: {0}")]
    Server(String),
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("refusal: {0}")]
    Refusal(String),
    #[error("unknown error: {0}")]
    Unknown(String),
}

impl LlmError {
    /// Classification from §16.3: only transient classes are retryable.
    pub fn retryable(&self) -> bool {
        matches!(self, LlmError::RateLimit(_) | LlmError::Timeout(_) | LlmError::Transport(_) | LlmError::Server(_))
    }
    pub fn class_name(&self) -> &'static str {
        match self {
            LlmError::RateLimit(_) => "rate_limit",
            LlmError::Auth(_) => "auth",
            LlmError::BadRequest(_) => "bad_request",
            LlmError::ContextOverflow(_) => "context_overflow",
            LlmError::Server(_) => "server",
            LlmError::Timeout(_) => "timeout",
            LlmError::Transport(_) => "transport",
            LlmError::Refusal(_) => "refusal",
            LlmError::Unknown(_) => "unknown",
        }
    }
}

#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError>;

    fn capabilities(&self, _model: &str) -> ModelCaps {
        ModelCaps::default()
    }
}

/// Map an HTTP status + body to a classified LlmError (shared by wire adapters).
pub fn classify_http_status(status: u16, body: &str) -> LlmError {
    let lower = body.to_lowercase();
    match status {
        429 => LlmError::RateLimit(body.to_string()),
        401 | 403 => LlmError::Auth(body.to_string()),
        400 => {
            if lower.contains("context")
                && (lower.contains("length") || lower.contains("overflow") || lower.contains("maximum") || lower.contains("token") || lower.contains("limit"))
            {
                LlmError::ContextOverflow(body.to_string())
            } else {
                LlmError::BadRequest(body.to_string())
            }
        }
        408 => LlmError::Timeout(body.to_string()),
        500..=599 => LlmError::Server(body.to_string()),
        _ => LlmError::Unknown(format!("HTTP {status}: {body}")),
    }
}

/// Render a `reqwest::Error` together with its cause chain into one readable
/// line. `reqwest::Error::to_string()` only prints a generic "error sending
/// request for url (...)" and hides whether the cause was DNS, TLS, a refused
/// connection, a reset, or a dropped response body.
pub(crate) fn describe_transport_error(e: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if parts.len() >= 5 {
            break;
        }
        let text = err.to_string();
        if !text.is_empty() && parts.last().map(|last| last == &text) != Some(true) {
            parts.push(text);
        }
        cur = err.source();
    }
    parts.join(": ")
}

/// Convert a `reqwest::Error` into a classified `LlmError`, keeping the full
/// cause chain in the message.
pub(crate) fn transport_or_timeout(e: &reqwest::Error) -> LlmError {
    let msg = describe_transport_error(e);
    if e.is_timeout() {
        LlmError::Timeout(msg)
    } else {
        LlmError::Transport(msg)
    }
}

/// Wrap an mpsc receiver as an `EventStream` (avoids an extra dependency).
pub(crate) fn stream_from_receiver(rx: tokio::sync::mpsc::Receiver<Result<StreamEvent, LlmError>>) -> EventStream {
    Box::pin(futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) }))
}

/// Header the Command Code gateway requires on every request (both the
/// Anthropic-compatible `/messages` and OpenAI-compatible `/chat/completions`
/// endpoints reject requests without it with HTTP 400 `session_id_required`).
pub const COMMANDCODE_SESSION_HEADER: &str = "CommandCode-Session-Id";

/// True when `base_url` targets the Command Code gateway (`commandcode.ai` or a
/// subdomain such as `api.commandcode.ai`).
pub fn is_commandcode_base_url(base_url: &str) -> bool {
    let rest = base_url.trim().split_once("://").map(|(_, r)| r).unwrap_or(base_url);
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(ipv6) = authority.strip_prefix('[') {
        ipv6.split(']').next().unwrap_or("")
    } else {
        authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority)
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "commandcode.ai" || host.ends_with(".commandcode.ai")
}

/// Stable `CommandCode-Session-Id` value for conversations on the Command Code
/// gateway: `TEA_COMMANDCODE_SESSION_ID` when the host sets one (the desktop
/// app passes one per conversation), otherwise a single value generated per
/// process and reused for every request it makes.
pub fn commandcode_session_id() -> String {
    if let Ok(v) = std::env::var("TEA_COMMANDCODE_SESSION_ID") {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        format!("tea-{:x}-{:x}", std::process::id(), nanos)
    })
    .clone()
}

/// Session header value for `base_url`, or `None` for providers that don't need it.
pub fn commandcode_session_id_for(base_url: &str) -> Option<String> {
    is_commandcode_base_url(base_url).then(commandcode_session_id)
}

/// Header the OpenCode Go gateway uses to route a conversation efficiently and
/// keep its prompt cache stable (`x-opencode-session`).
pub const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

/// True when `base_url` targets the OpenCode gateway (`opencode.ai` or a
/// subdomain such as `inference.opencode.ai`).
pub fn is_opencode_base_url(base_url: &str) -> bool {
    let rest = base_url.trim().split_once("://").map(|(_, r)| r).unwrap_or(base_url);
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(ipv6) = authority.strip_prefix('[') {
        ipv6.split(']').next().unwrap_or("")
    } else {
        authority.rsplit_once(':').map(|(h, _)| h).unwrap_or(authority)
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

/// Stable `x-opencode-session` value for conversations on the OpenCode gateway:
/// `TEA_OPENCODE_SESSION_ID` when the host sets one (the desktop app passes one
/// per conversation), otherwise a single value generated per process and
/// reused for every request it makes.
pub fn opencode_session_id() -> String {
    if let Ok(v) = std::env::var("TEA_OPENCODE_SESSION_ID") {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        format!("tea-{:x}-{:x}", std::process::id(), nanos)
    })
    .clone()
}

/// Session header value for `base_url`, or `None` for providers that don't need it.
pub fn opencode_session_id_for(base_url: &str) -> Option<String> {
    is_opencode_base_url(base_url).then(opencode_session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_status() {
        assert!(matches!(classify_http_status(429, "slow down"), LlmError::RateLimit(_)));
        assert!(matches!(classify_http_status(401, "bad key"), LlmError::Auth(_)));
        assert!(matches!(classify_http_status(400, "This model's maximum context length is 128000 tokens"), LlmError::ContextOverflow(_)));
        assert!(matches!(classify_http_status(400, "invalid parameter"), LlmError::BadRequest(_)));
        assert!(matches!(classify_http_status(503, "unavailable"), LlmError::Server(_)));
        assert!(classify_http_status(429, "").retryable());
        assert!(!classify_http_status(400, "bad").retryable());
    }

    #[test]
    fn reasoning_effort_normalization() {
        assert_eq!(normalize_reasoning_effort("").unwrap(), None);
        assert_eq!(normalize_reasoning_effort("  ").unwrap(), None);
        assert_eq!(normalize_reasoning_effort("default").unwrap(), None);
        assert_eq!(normalize_reasoning_effort(" AUTO ").unwrap(), None);
        for level in ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh"] {
            assert_eq!(normalize_reasoning_effort(level).unwrap(), Some(level.to_string()));
            assert_eq!(normalize_reasoning_effort(&format!(" {} ", level.to_ascii_uppercase())).unwrap(), Some(level.to_string()));
        }
        // "none" is an alias for "off".
        assert_eq!(normalize_reasoning_effort("none").unwrap(), Some("off".to_string()));
        // Custom safe tokens pass through.
        assert_eq!(normalize_reasoning_effort("very_high").unwrap(), Some("very_high".to_string()));
        // Malformed / injection-shaped inputs are rejected.
        let too_long = "a".repeat(33);
        for bad in ["bad level", "high\n--flag", "--high", "4x", too_long.as_str()] {
            assert!(normalize_reasoning_effort(bad).is_err(), "{bad:?} must be rejected");
        }
        let err = normalize_reasoning_effort("bad level").unwrap_err();
        assert!(err.contains("invalid reasoning effort `bad level`"), "{err}");
    }

    #[test]
    fn opencode_hosts_need_a_session_header() {
        assert!(is_opencode_base_url("https://opencode.ai/inference/go/anthropic"));
        assert!(is_opencode_base_url("https://inference.opencode.ai/v1"));
        assert!(is_opencode_base_url("HTTPS://OpenCode.AI:443"));
        assert!(!is_opencode_base_url("https://api.anthropic.com"));
        assert!(!is_opencode_base_url("https://notopencode.ai"));
        assert!(!is_opencode_base_url("https://evil.com/opencode.ai"));
        let id = opencode_session_id_for("https://opencode.ai/inference/go/anthropic").expect("opencode needs a session id");
        assert!(!id.trim().is_empty());
        assert_eq!(Some(id.clone()), opencode_session_id_for("https://opencode.ai/inference/go/anthropic"));
        assert_eq!(None, opencode_session_id_for("https://api.anthropic.com"));
    }

    #[test]
    fn commandcode_hosts_need_a_session_header() {
        assert!(is_commandcode_base_url("https://api.commandcode.ai/provider"));
        assert!(is_commandcode_base_url("https://api.commandcode.ai/provider/v1"));
        assert!(is_commandcode_base_url("HTTPS://CommandCode.AI"));
        assert!(is_commandcode_base_url("https://commandcode.ai:443/provider"));
        assert!(!is_commandcode_base_url("https://api.anthropic.com"));
        assert!(!is_commandcode_base_url("https://notcommandcode.ai"));
        assert!(!is_commandcode_base_url("https://evil.com/api.commandcode.ai"));
        assert!(!is_commandcode_base_url("http://127.0.0.1:8080"));
        let id = commandcode_session_id_for("https://api.commandcode.ai/provider").expect("Command Code needs a session id");
        assert!(!id.trim().is_empty(), "session id must not be empty");
        assert_eq!(Some(id.clone()), commandcode_session_id_for("https://api.commandcode.ai/provider"), "stable across calls");
        assert_eq!(None, commandcode_session_id_for("https://api.anthropic.com"));
    }

    #[test]
    fn stream_event_serde() {
        let ev = StreamEvent::tool_call_done("c1", "read", serde_json::json!({"path": "a"}));
        let s = serde_json::to_string(&ev).unwrap();
        let back: StreamEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(ev, back);
        let sig = StreamEvent::ReasoningSignature { signature: "sig123".into() };
        let s = serde_json::to_string(&sig).unwrap();
        assert!(s.contains("\"reasoning_signature\""), "{s}");
        let back: StreamEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(sig, back);
    }
}
