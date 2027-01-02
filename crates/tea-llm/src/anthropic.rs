use crate::claude;
use crate::provider::*;
use crate::refused::Refusals;
use crate::sse::{strict_tool_arguments, SseReader};
use crate::utf8::Utf8Stream;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tea_protocol::{Block, FinishReason, Role, Usage};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Build an Anthropic Messages `/v1/messages` request body (no prompt-cache
/// markers — see [`build_request_with_cache`]).
pub fn build_request(req: &ModelRequest) -> Value {
    build_request_with_cache(req, false)
}

/// Build an Anthropic Messages `/v1/messages` request body.
///
/// When `cache` is true, prompt-caching breakpoints (`cache_control:
/// {"type": "ephemeral"}`) are attached to the stable prefix: the system
/// prompt, the last tool definition, and the last content block of the final
/// message (Anthropic allows up to 4 breakpoints). Only enable this against
/// Anthropic's own API — some relays reject the extra field.
pub fn build_request_with_cache(req: &ModelRequest, cache: bool) -> Value {
    build(req, cache, &HashSet::new())
}

/// Identifies thinking by what the provider has signed or encrypted.
fn mark(secret: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    secret.hash(&mut hasher);
    hasher.finish()
}

/// `refused`: thinking that the API does not want back, by its mark.
fn build(req: &ModelRequest, cache: bool, refused: &HashSet<u64>) -> Value {
    let settings = claude::settings(&req.model, req.reasoning_effort.as_deref(), req.max_output_tokens);
    let mut thinking = settings.thinking;
    // Claude takes thinking back only with its signature. Other providers of
    // this API may send it without one, and get it back while it is off.
    let unsigned = claude::Claude::named(&req.model).is_none() && !thinking.as_ref().is_some_and(|thinking| thinking["type"] == "enabled");
    let mut system = String::new();
    let mut messages: Vec<Value> = Vec::new();
    for m in &req.messages {
        let (role, blocks) = match m.role {
            Role::System => {
                if !system.is_empty() {
                    system.push('\n');
                }
                system.push_str(&m.text());
                continue;
            }
            Role::User => ("user", user_blocks(&m.content)),
            Role::Assistant => ("assistant", assistant_blocks(&m.content, unsigned, refused)),
        };
        // Nothing may be left of a reply that was stopped while the model was
        // thinking. Messages of the same role may follow each other.
        if !blocks.is_empty() {
            messages.push(json!({"role": role, "content": blocks}));
        }
    }
    if claude::turn_starts_with_thinking(&req.model) && !turn_has_its_thinking(&messages) {
        thinking = None;
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": settings.max_tokens,
        "messages": messages,
        "stream": true
    });
    if !system.is_empty() {
        if cache {
            body["system"] = json!([{
                "type": "text",
                "text": system,
                "cache_control": {"type": "ephemeral"}
            }]);
        } else {
            body["system"] = json!(system);
        }
    }
    if !req.tools.is_empty() {
        let mut tools: Vec<Value> = req.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema})).collect();
        if cache {
            if let Some(last) = tools.last_mut() {
                last["cache_control"] = json!({"type": "ephemeral"});
            }
        }
        body["tools"] = Value::Array(tools);
    }
    if cache {
        // Mark the last cacheable block of the final message so each turn's
        // prefix is reused on the next request.
        if let Some(last_msg) = body["messages"].as_array_mut().and_then(|m| m.last_mut()) {
            if let Some(blocks) = last_msg["content"].as_array_mut() {
                if let Some(last_block) = blocks.last_mut() {
                    let kind = last_block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if matches!(kind, "text" | "tool_result" | "tool_use" | "image" | "document") {
                        last_block["cache_control"] = json!({"type": "ephemeral"});
                    }
                }
            }
        }
    }
    if let Some(thinking) = thinking {
        body["thinking"] = thinking;
    }
    if let Some(effort) = settings.effort {
        body["output_config"] = json!({"effort": effort});
    }
    if let Some(temperature) = req.temperature.filter(|_| settings.temperature) {
        body["temperature"] = json!(temperature);
    }
    body
}

/// A text, unless there is nothing in it. The API refuses those.
fn text_block(text: &str) -> Option<Value> {
    (!text.trim().is_empty()).then(|| json!({"type": "text", "text": text}))
}

fn image_block(media_type: &str, data: &str) -> Option<Value> {
    (!data.is_empty()).then(|| json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}))
}

fn user_blocks(content: &[Block]) -> Vec<Value> {
    let block = |block: &Block| match block {
        Block::Text { text } => text_block(text),
        Block::Image { media_type, data } => image_block(media_type, data),
        Block::ToolResult { call_id, content, is_error } => {
            let text: String = content.iter().filter_map(Block::as_text).collect();
            let images: Vec<Value> = content
                .iter()
                .filter_map(|block| match block {
                    Block::Image { media_type, data } => image_block(media_type, data),
                    _ => None,
                })
                .collect();
            let content = if images.is_empty() { json!(text) } else { text_block(&text).into_iter().chain(images).collect() };
            Some(json!({"type": "tool_result", "tool_use_id": call_id, "content": content, "is_error": is_error}))
        }
        _ => None,
    };
    content.iter().filter_map(block).collect()
}

/// `unsigned`: whether thinking without a signature is sent back too.
fn assistant_blocks(content: &[Block], unsigned: bool, refused: &HashSet<u64>) -> Vec<Value> {
    let block = |block: &Block| match block {
        Block::Text { text } => text_block(text),
        Block::Reasoning { text, signature } => match signature.as_deref().filter(|signature| !signature.is_empty()) {
            Some(signature) => (!refused.contains(&mark(signature))).then(|| json!({"type": "thinking", "thinking": text, "signature": signature})),
            None => unsigned.then(|| {
                let mut block = json!({"type": "thinking", "thinking": text});
                if let Some(signature) = signature {
                    block["signature"] = json!(signature);
                }
                block
            }),
        },
        Block::RedactedReasoning { data } => (!refused.contains(&mark(data))).then(|| json!({"type": "redacted_thinking", "data": data})),
        Block::ToolCall { id, name, arguments } => Some(json!({"type": "tool_use", "id": id, "name": name, "input": arguments})),
        _ => None,
    };
    let mut blocks: Vec<Value> = content.iter().filter_map(block).collect();
    // The API refuses a reply that ends with thinking. One that was stopped or cut off can.
    while blocks.last().is_some_and(|block| matches!(block["type"].as_str(), Some("thinking" | "redacted_thinking"))) {
        blocks.pop();
    }
    blocks
}

/// Whether the replies since the user last wrote something begin with thinking.
/// They do not after the start of a turn was folded into a summary.
fn turn_has_its_thinking(messages: &[Value]) -> bool {
    let has_results = |message: &Value| message["content"].as_array().is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"));
    let mut first_reply = None;
    let mut rest = messages;
    loop {
        let from_user = rest.iter().rev().take_while(|message| message["role"] == "user").count();
        let (before, from_user) = rest.split_at(rest.len() - from_user);
        if !from_user.is_empty() && !from_user.iter().any(has_results) {
            break;
        }
        let Some((reply, before)) = before.split_last() else { break };
        first_reply = Some(reply);
        rest = before;
    }
    first_reply.is_none_or(|reply| matches!(reply["content"][0]["type"].as_str(), Some("thinking" | "redacted_thinking")))
}

#[derive(Default)]
pub struct AnthropicStreamState {
    /// index -> (id, name, accumulated args, initial input was an empty object)
    pending: HashMap<u64, (String, String, String, bool)>,
    finished: bool,
    error: Option<String>,
}

impl AnthropicStreamState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed_event(&mut self, event_name: &str, data: &str) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if matches!(event_name, "ping" | "keepalive") || (event_name.is_empty() && data.trim().is_empty()) {
            return out;
        }
        let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(data.trim()) else {
            return self.fail("invalid Anthropic stream event");
        };
        let typ = v.get("type").and_then(|x| x.as_str()).unwrap_or(event_name);
        if event_name == "error" || typ == "error" || v.get("error").is_some_and(|e| !e.is_null()) {
            return self.fail(data);
        }
        if self.finished {
            return out;
        }
        match typ {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    out.push(StreamEvent::Usage { usage: parse_usage(u) });
                }
            }
            "content_block_start" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0);
                let cb = &v["content_block"];
                if let (Some("redacted_thinking"), Some(data)) = (cb["type"].as_str(), cb["data"].as_str()) {
                    out.push(StreamEvent::RedactedReasoning { data: data.to_string() });
                }
                if cb.get("type").and_then(|x| x.as_str()) == Some("tool_use") {
                    let id = cb.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let name = cb.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let initial = cb.get("input");
                    let (args, empty_initial) = match initial {
                        Some(v @ Value::Object(map)) if !map.is_empty() => (serde_json::to_string(v).unwrap_or_default(), false),
                        Some(Value::Object(_)) | None => (String::new(), true),
                        Some(v) => (serde_json::to_string(v).unwrap_or_default(), false),
                    };
                    self.pending.insert(idx, (id.clone(), name.clone(), args, empty_initial));
                    out.push(StreamEvent::ToolCallStart { id, name });
                }
            }
            "content_block_delta" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0);
                let d = &v["delta"];
                match d.get("type").and_then(|x| x.as_str()) {
                    Some("text_delta") => {
                        if let Some(t) = d.get("text").and_then(|x| x.as_str()) {
                            if !t.is_empty() {
                                out.push(StreamEvent::text(t));
                            }
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = d.get("thinking").and_then(|x| x.as_str()) {
                            if !t.is_empty() {
                                out.push(StreamEvent::ReasoningDelta { text: t.to_string() });
                            }
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(sig) = d.get("signature").and_then(|x| x.as_str()) {
                            if !sig.is_empty() {
                                out.push(StreamEvent::ReasoningSignature { signature: sig.to_string() });
                            }
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(ent) = self.pending.get_mut(&idx) {
                            if let Some(p) = d.get("partial_json").and_then(|x| x.as_str()) {
                                if ent.3 && ent.2.is_empty() {
                                    ent.2.push_str(p);
                                    ent.3 = false;
                                } else {
                                    ent.2.push_str(p);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0);
                if let Some((id, name, args, empty_initial)) = self.pending.remove(&idx) {
                    let raw = if args.trim().is_empty() && empty_initial { "{}" } else { args.as_str() };
                    let arguments = strict_tool_arguments(raw);
                    out.push(StreamEvent::tool_call_done(id, name, arguments));
                } else {
                    out.push(StreamEvent::BlockEnd);
                }
            }
            "message_delta" => {
                if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                    out.push(StreamEvent::Usage { usage: parse_usage(u) });
                }
                if let Some(sr) = v.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                    out.push(StreamEvent::Finish { reason: map_stop(sr), raw: Some(sr.to_string()) });
                    self.finished = true;
                }
            }
            "message_stop" => {
                if !self.pending.is_empty() {
                    return self.fail("message stopped with an incomplete tool block");
                }
                out.push(StreamEvent::Finish { reason: FinishReason::Stop, raw: None });
                self.finished = true;
            }
            _ => {}
        }
        out
    }

    fn fail(&mut self, message: &str) -> Vec<StreamEvent> {
        self.pending.clear();
        self.error = Some(message.to_string());
        self.finished = true;
        Vec::new()
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.fail("unexpected EOF before message_stop or stop_reason")
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

fn map_stop(raw: &str) -> FinishReason {
    match raw {
        "end_turn" | "stop_sequence" => FinishReason::Stop,
        "max_tokens" | "model_context_window_exceeded" => FinishReason::Length,
        "tool_use" => FinishReason::ToolCalls,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Error,
    }
}

fn parse_usage(u: &Value) -> Usage {
    Usage {
        input_tokens: u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        output_tokens: u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        cache_read_tokens: u.get("cache_read_input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        cache_creation_tokens: u.get("cache_creation_input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
    }
}

/// Anthropic Messages provider.
pub struct AnthropicProvider {
    base_url: String,
    api_key: String,
    /// Send `Authorization: Bearer <key>` instead of `x-api-key` (for relays and
    /// Anthropic-compatible gateways that expect ANTHROPIC_AUTH_TOKEN-style auth).
    auth_bearer: bool,
    /// Attach `cache_control` prompt-cache breakpoints. Enabled automatically
    /// for Anthropic's own API (`api.anthropic.com`); relays can opt out via
    /// [`AnthropicProvider::with_cache_breakpoints`].
    prompt_cache: bool,
    /// `CommandCode-Session-Id` value: `Some` only for the Command Code gateway,
    /// which rejects requests without a stable per-conversation session id.
    commandcode_session: Option<String>,
    /// `x-opencode-session` value: `Some` only for the OpenCode Go gateway,
    /// which uses a stable per-conversation id for routing and prompt caching.
    opencode_session: Option<String>,
    refusals: Refusals,
    /// Thinking that belongs to a conversation as it was before it was
    /// shortened or edited.
    refused_thinking: Mutex<HashSet<u64>>,
    client: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let client = streaming_client(LONGEST_SILENCE);
        let prompt_cache = base_url.contains("api.anthropic.com");
        let commandcode_session = crate::provider::commandcode_session_id_for(&base_url);
        let opencode_session = crate::provider::opencode_session_id_for(&base_url);
        let (refusals, refused_thinking) = Default::default();
        Self { base_url, api_key: api_key.into(), auth_bearer: false, prompt_cache, commandcode_session, opencode_session, refusals, refused_thinking, client }
    }

    fn refused_thinking(&self) -> MutexGuard<'_, HashSet<u64>> {
        self.refused_thinking.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Learn from a request that was refused. Whether it helps to send it again.
    ///
    /// The newest models check that nothing before their thinking has changed,
    /// which folding a long conversation does. Without the thinking there is
    /// nothing to check.
    fn learn(&self, sent: &Value, error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        if !(lower.contains("thinking") && (lower.contains("signature") || lower.contains("cannot be modified"))) {
            return self.refusals.learn(sent, error);
        }
        let messages = sent["messages"].as_array().into_iter().flatten();
        let blocks = messages.flat_map(|message| message["content"].as_array().into_iter().flatten());
        let marks: Vec<u64> = blocks.filter_map(|block| block["signature"].as_str().or(block["data"].as_str())).map(mark).collect();
        self.refused_thinking().extend(&marks);
        !marks.is_empty()
    }

    /// Override the `CommandCode-Session-Id` header value (`None` disables it).
    pub fn with_commandcode_session(mut self, session: Option<String>) -> Self {
        self.commandcode_session = session;
        self
    }

    /// Override the `x-opencode-session` header value (`None` disables it).
    pub fn with_opencode_session(mut self, session: Option<String>) -> Self {
        self.opencode_session = session;
        self
    }

    /// Explicitly enable or disable prompt-cache breakpoints.
    pub fn with_cache_breakpoints(mut self, yes: bool) -> Self {
        self.prompt_cache = yes;
        self
    }

    /// Switch the authentication header to `Authorization: Bearer <key>`.
    pub fn with_bearer(mut self, yes: bool) -> Self {
        self.auth_bearer = yes;
        self
    }

    pub fn from_env() -> Self {
        let base_url = std::env::var("TEA_ANTHROPIC_BASE_URL").unwrap_or_else(|_| "https://api.anthropic.com".into());
        let api_key = std::env::var("TEA_API_KEY").or_else(|_| std::env::var("ANTHROPIC_API_KEY")).unwrap_or_default();
        Self::new(base_url, api_key)
    }

    fn messages_url(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/messages", self.base_url)
        } else {
            format!("{}/v1/messages", self.base_url)
        }
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
        crate::models::validate_base_url(&self.base_url).map_err(LlmError::BadRequest)?;
        let url = self.messages_url();
        if cancel.is_cancelled() {
            return Err(crate::cancelled_error());
        }
        let resp = loop {
            let mut body = build(&req, self.prompt_cache, &self.refused_thinking());
            self.refusals.apply(&mut body);
            let mut http = self.client.post(&url);
            http = if self.auth_bearer { http.header("Authorization", format!("Bearer {}", self.api_key)) } else { http.header("x-api-key", &self.api_key) };
            if let Some(session) = &self.commandcode_session {
                http = http.header(crate::provider::COMMANDCODE_SESSION_HEADER, session);
            }
            if let Some(session) = &self.opencode_session {
                http = http.header(crate::provider::OPENCODE_SESSION_HEADER, session);
            }
            http = http.header("anthropic-version", "2023-06-01").header("content-type", "application/json").header("accept", "text/event-stream");
            match send(http.json(&body), &cancel).await? {
                Ok(resp) => break resp,
                Err((400, error)) if self.learn(&body, &error) => {}
                Err((status, error)) => return Err(classify_http_status(status, &error)),
            }
        };
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, LlmError>>(256);
        tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut reader = SseReader::new();
            let mut state = AnthropicStreamState::new();
            let mut utf8 = Utf8Stream::new();
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(crate::cancelled_error())).await;
                        return;
                    }
                    _ = tx.closed() => return,
                    chunk = stream.next() => {
                        match chunk {
                            None => break,
                            Some(Err(e)) => {
                                let _ = tx.send(Err(transport_or_timeout(&e))).await;
                                return;
                            }
                            Some(Ok(bytes)) => {
                                let s = utf8.push(&bytes);
                                for (ev_name, data) in reader.feed(&s) {
                                    for ev in state.feed_event(&ev_name, &data) {
                                        if tx.send(Ok(ev)).await.is_err() {
                                            return;
                                        }
                                    }
                                    if let Some(error) = state.take_error() {
                                        let _ = tx.send(Err(LlmError::Server(format!("anthropic stream error: {error}")))).await;
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Flush any bytes still held by the incremental UTF-8 decoder, then
            // any trailing SSE frame that was not terminated by a blank line.
            let tail = utf8.finish();
            let mut frames = reader.feed(&tail);
            if let Some(frame) = reader.flush() {
                frames.push(frame);
            }
            for (ev_name, data) in frames {
                for ev in state.feed_event(&ev_name, &data) {
                    let _ = tx.send(Ok(ev)).await;
                }
                if let Some(error) = state.take_error() {
                    let _ = tx.send(Err(LlmError::Server(format!("anthropic stream error: {error}")))).await;
                    return;
                }
            }
            if !state.is_finished() {
                let _ = tx.send(Err(LlmError::Transport("provider stream ended before message_stop/stop_reason".into()))).await;
            }
        });
        Ok(stream_from_receiver(rx))
    }

    fn capabilities(&self, model: &str) -> ModelCaps {
        let context_window = crate::caps::context_window_for_model(model);
        let caps = crate::caps::anthropic_caps();
        ModelCaps { context_window: context_window.or(caps.context_window), max_output: Some(claude::default_max_tokens(model, None).into()), ..caps }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::{Message, ToolSpec};

    #[test]
    fn request_shape() {
        let req = ModelRequest {
            model: "anthropic-test".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("hi"),
                Message::assistant(vec![Block::ToolCall { id: "tu_1".into(), name: "read".into(), arguments: json!({"path": "a"}) }]),
                Message::user_blocks(vec![Block::ToolResult { call_id: "tu_1".into(), content: vec![Block::text("ok")], is_error: false }]),
            ],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "read file".into(),
                schema: json!({"type": "object"}),
                read_only: true,
                parallel_safe: true,
                irreversible: false,
            }],
            max_output_tokens: Some(512),
            temperature: Some(0.0),
            reasoning_effort: None,
        };
        let body = build_request(&req);
        assert_eq!(body["system"], "sys");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "tu_1");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(body["max_tokens"], 512);
    }

    #[test]
    fn user_image_blocks_serialize_as_anthropic_base64_images() {
        let req = ModelRequest {
            model: "anthropic-test".into(),
            messages: vec![
                Message::system("sys"),
                tea_protocol::user_message_with_images("what is this?", &[]),
                Message::user_blocks(vec![Block::text("look"), Block::Image { media_type: "image/png".into(), data: "QUJD".into() }]),
            ],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request(&req);
        let blocks = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0], json!({"type": "text", "text": "look"}));
        assert_eq!(blocks[1], json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}));
        // Plain text-only messages still serialize as a single text block.
        assert_eq!(body["messages"][0]["content"][0]["type"], "text");
    }

    #[test]
    fn tool_result_with_image_serializes_content_blocks() {
        let req = ModelRequest {
            model: "anthropic-test".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("look at the screen"),
                Message::assistant(vec![Block::ToolCall { id: "tu_1".into(), name: "computer".into(), arguments: json!({"action": "screenshot"}) }]),
                Message::user_blocks(vec![Block::ToolResult {
                    call_id: "tu_1".into(),
                    content: vec![Block::text("screenshot saved (1x1 px)"), Block::Image { media_type: "image/png".into(), data: "QUJD".into() }],
                    is_error: false,
                }]),
            ],
            tools: vec![],
            max_output_tokens: Some(256),
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request(&req);
        let result = &body["messages"][2]["content"][0];
        assert_eq!(result["type"], "tool_result");
        assert_eq!(result["tool_use_id"], "tu_1");
        assert_eq!(result["is_error"], false);
        let parts = result["content"].as_array().expect("multimodal tool_result content must be an array");
        assert_eq!(parts.len(), 2, "{result}");
        assert_eq!(parts[0], json!({"type": "text", "text": "screenshot saved (1x1 px)"}));
        assert_eq!(parts[1], json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}));

        // Image-only tool result: no empty text entry.
        let req2 = ModelRequest {
            model: "anthropic-test".into(),
            messages: vec![Message::user_blocks(vec![Block::ToolResult {
                call_id: "tu_2".into(),
                content: vec![Block::Image { media_type: "image/png".into(), data: "REVG".into() }],
                is_error: true,
            }])],
            tools: vec![],
            max_output_tokens: Some(256),
            temperature: None,
            reasoning_effort: None,
        };
        let body2 = build_request(&req2);
        let result2 = &body2["messages"][0]["content"][0];
        let parts2 = result2["content"].as_array().expect("array content");
        assert_eq!(parts2.len(), 1, "{result2}");
        assert_eq!(parts2[0]["type"], "image");
        assert_eq!(result2["is_error"], true);

        // Text-only tool results keep the plain string content shape.
        let req3 = ModelRequest {
            model: "anthropic-test".into(),
            messages: vec![Message::user_blocks(vec![Block::ToolResult { call_id: "tu_3".into(), content: vec![Block::text("plain")], is_error: false }])],
            tools: vec![],
            max_output_tokens: Some(256),
            temperature: None,
            reasoning_effort: None,
        };
        let body3 = build_request(&req3);
        assert_eq!(body3["messages"][0]["content"][0]["content"], "plain");
    }

    #[test]
    fn prompt_cache_breakpoints_are_opt_in() {
        let req = ModelRequest {
            model: "anthropic-test".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("hi"),
                Message::assistant(vec![Block::ToolCall { id: "tu_1".into(), name: "read".into(), arguments: json!({"path": "a"}) }]),
                Message::user_blocks(vec![Block::ToolResult { call_id: "tu_1".into(), content: vec![Block::text("ok")], is_error: false }]),
            ],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "read file".into(),
                schema: json!({"type": "object"}),
                read_only: true,
                parallel_safe: true,
                irreversible: false,
            }],
            max_output_tokens: Some(512),
            temperature: None,
            reasoning_effort: None,
        };
        // Default (relay-safe): no cache_control anywhere, system stays a string.
        let plain = build_request(&req);
        assert_eq!(plain["system"], "sys");
        assert!(plain["tools"][0].get("cache_control").is_none());
        assert!(plain["messages"][2]["content"][0].get("cache_control").is_none());

        // Cached: system + last tool + last block of the final message.
        let cached = build_request_with_cache(&req, true);
        assert_eq!(cached["system"][0]["type"], "text");
        assert_eq!(cached["system"][0]["text"], "sys");
        assert_eq!(cached["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(cached["tools"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(cached["messages"][2]["content"][0]["cache_control"]["type"], "ephemeral");
        assert!(cached["messages"][1]["content"][0].get("cache_control").is_none());

        // A thinking block as the final block must not receive cache_control.
        let mut think_req = req.clone();
        think_req.messages = vec![Message::system("sys"), Message::assistant(vec![Block::Reasoning { text: "t".into(), signature: None }])];
        let cached = build_request_with_cache(&think_req, true);
        assert!(cached["messages"][0]["content"][0].get("cache_control").is_none());

        // Official Anthropic API enables caching by default; relays opt in.
        assert!(AnthropicProvider::new("https://api.anthropic.com", "k").prompt_cache);
        assert!(!AnthropicProvider::new("https://relay.example.com", "k").prompt_cache);
        assert!(AnthropicProvider::new("https://relay.example.com", "k").with_cache_breakpoints(true).prompt_cache);
    }

    #[test]
    fn stream_events() {
        let mut st = AnthropicStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_event(
            "message_start",
            r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"cache_read_input_tokens":8,"cache_creation_input_tokens":2}}}"#,
        ));
        evs.extend(st.feed_event("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#));
        evs.extend(st.feed_event("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#));
        evs.extend(st.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        evs.extend(st.feed_event(
            "content_block_start",
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_1","name":"read","input":{}}}"#,
        ));
        evs.extend(st.feed_event(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.txt\"}"}}"#,
        ));
        evs.extend(st.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":1}"#));
        evs.extend(st.feed_event("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}"#));

        assert!(evs.iter().any(|e| matches!(e, StreamEvent::TextDelta { text } if text == "Hi")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { name, arguments, .. } if name == "read" && arguments["path"] == "a.txt")));
        assert!(evs.iter().any(
            |e| matches!(e, StreamEvent::Usage { usage } if usage.input_tokens == 12 && usage.cache_read_tokens == 8 && usage.cache_creation_tokens == 2)
        ));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::ToolCalls, .. })));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::Usage { usage } if usage.output_tokens == 7)));

        // A genuinely truncated tool input is marked as a protocol error and
        // never partially exposed as executable arguments.
        let mut bad = AnthropicStreamState::new();
        let mut bad_evs = Vec::new();
        bad_evs.extend(bad.feed_event(
            "content_block_start",
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_bad","name":"write","input":{}}}"#,
        ));
        bad_evs.extend(bad.feed_event(
            "content_block_delta",
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.txt\",\"content\":\"half"}}"#,
        ));
        bad_evs.extend(bad.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        let args = bad_evs
            .iter()
            .find_map(|e| match e {
                StreamEvent::ToolCallDone { arguments, .. } => Some(arguments),
                _ => None,
            })
            .expect("tool call event");
        assert!(args.get(crate::sse::INVALID_TOOL_ARGUMENTS_KEY).and_then(Value::as_str).is_some());
        assert!(args.get("content").is_none());
    }

    #[test]
    fn thinking_block_streams_reasoning_and_signature() {
        let mut st = AnthropicStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_event("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#));
        evs.extend(
            st.feed_event("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"deep thought"}}"#),
        );
        evs.extend(st.feed_event("content_block_delta", r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig123"}}"#));
        evs.extend(st.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ReasoningDelta { text } if text == "deep thought")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ReasoningSignature { signature } if signature == "sig123")));
    }

    #[test]
    fn request_builder_roundtrips_thinking_signature() {
        let req = ModelRequest {
            model: "glm-5.3".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("hi"),
                Message::assistant(vec![
                    Block::Reasoning { text: "why".into(), signature: Some("sig123".into()) },
                    Block::ToolCall { id: "tu_1".into(), name: "read".into(), arguments: json!({"path": "a"}) },
                ]),
            ],
            tools: vec![],
            max_output_tokens: Some(64),
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request(&req);
        let blocks = body["messages"][1]["content"].as_array().expect("assistant content blocks");
        assert_eq!(blocks[0]["type"], "thinking");
        assert_eq!(blocks[0]["thinking"], "why");
        assert_eq!(blocks[0]["signature"], "sig123");
        assert_eq!(blocks[1]["type"], "tool_use");
    }

    /// A reply may have been stopped, or cut off, between the thinking and the answer.
    #[test]
    fn a_reply_that_ends_with_thinking_is_sent_without_that_thinking() {
        let thinking = || Block::Reasoning { text: "hm".into(), signature: Some("sig".into()) };
        let hidden = || Block::RedactedReasoning { data: "secret".into() };
        for model in ["claude-opus-5-6", "claude-sonnet-4-5", "glm-5.3"] {
            let sent = |reply: Vec<Block>| {
                let messages = vec![Message::user("one"), Message::assistant(reply), Message::user("two")];
                let req = ModelRequest { model: model.into(), messages, tools: vec![], max_output_tokens: Some(64), temperature: None, reasoning_effort: None };
                let body = build_request(&req);
                let kinds = |message: &Value| message["content"].as_array().unwrap().iter().map(|block| block["type"].clone()).collect::<Vec<_>>();
                body["messages"].as_array().unwrap().iter().map(kinds).collect::<Vec<_>>()
            };
            assert_eq!(sent(vec![thinking()]), [["text"], ["text"]], "{model}");
            assert_eq!(sent(vec![thinking(), hidden()]), [["text"], ["text"]], "{model}");
            assert_eq!(sent(vec![thinking(), Block::text("part"), thinking()]), [vec!["text"], vec!["thinking", "text"], vec!["text"]], "{model}");
            assert_eq!(sent(vec![hidden(), Block::text("all")]), [vec!["text"], vec!["redacted_thinking", "text"], vec!["text"]], "{model}");
        }
    }

    /// One-shot local server that records the request head and answers 401.
    async fn capture_unauthorized() -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let mut head = String::new();
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                head.push_str(&String::from_utf8_lossy(&buf[..n]));
                if head.contains("\r\n\r\n") {
                    break;
                }
            }
            let _ = sock.write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 2\r\nconnection: close\r\n\r\nno").await;
            let _ = tx.send(head);
        });
        (format!("http://{addr}"), rx)
    }

    fn effort_req(effort: Option<&str>, max_output_tokens: Option<u32>) -> ModelRequest {
        ModelRequest {
            model: "glm-5.3".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            max_output_tokens,
            temperature: Some(0.0),
            reasoning_effort: effort.map(str::to_string),
        }
    }

    #[test]
    fn reasoning_effort_maps_to_anthropic_thinking() {
        // None: unchanged request, no thinking block, temperature kept.
        let body = build_request(&effort_req(None, Some(8192)));
        assert!(body.get("thinking").is_none());
        assert_eq!(body["temperature"], 0.0);

        // off: thinking explicitly disabled, temperature stays.
        let body = build_request(&effort_req(Some("off"), Some(8192)));
        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert_eq!(body["temperature"], 0.0);

        // low / medium / high: enabled with the documented budgets, no temperature.
        let body = build_request(&effort_req(Some("low"), Some(8192)));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 1024}));
        assert!(body.get("temperature").is_none(), "temperature must be omitted when thinking is enabled");

        let body = build_request(&effort_req(Some("medium"), Some(8192)));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 4096}));
        assert!(body.get("temperature").is_none());

        let body = build_request(&effort_req(Some("high"), Some(8192)));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 8191}));
        assert!(body.get("temperature").is_none());

        // high is capped at 8192 and at max_tokens - 1.
        let body = build_request(&effort_req(Some("high"), Some(12000)));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 8192}));
        let body = build_request(&effort_req(Some("high"), Some(2048)));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 2047}));
    }

    #[test]
    fn reasoning_thinking_omitted_when_max_tokens_too_small() {
        // Anthropic requires max_tokens > budget_tokens (and > 1024).
        for level in ["low", "medium", "high"] {
            let body = build_request(&effort_req(Some(level), Some(1024)));
            assert!(body.get("thinking").is_none(), "{level} must be skipped at max_tokens=1024: {body}");
            assert_eq!(body["temperature"], 0.0);
            let body = build_request(&effort_req(Some(level), Some(512)));
            assert!(body.get("thinking").is_none(), "{level} must be skipped at max_tokens=512: {body}");
        }
        // medium budget (4096) does not fit in max_tokens=2048.
        let body = build_request(&effort_req(Some("medium"), Some(2048)));
        assert!(body.get("thinking").is_none());
        // low does fit in max_tokens=1025.
        let body = build_request(&effort_req(Some("low"), Some(1025)));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 1024}));
        // default max_tokens (8192) works for every level with None.
        let body = build_request(&effort_req(Some("medium"), None));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 4096}));
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn high_tier_reasoning_effort_extends_anthropic_thinking_budgets() {
        // minimal shares low's 1024 budget; default max_tokens stays 8192.
        let body = build_request(&effort_req(Some("minimal"), None));
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 1024}));
        assert!(body.get("temperature").is_none());

        // None max_output_tokens: the default max_tokens grows so the budget fits AND
        // leaves 4096 tokens of answer headroom (high used to leave only 1 token).
        let body = build_request(&effort_req(Some("high"), None));
        assert_eq!(body["max_tokens"], 12288);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 8192}));
        assert!(body.get("temperature").is_none());
        for (level, max_tokens, budget) in
            [("xhigh", 20480, 16384), ("max", 36864, 32768), ("ultra", 53248, 49152), ("ultrahigh", 53248, 49152), ("ultra-high", 53248, 49152)]
        {
            let body = build_request(&effort_req(Some(level), None));
            assert_eq!(body["max_tokens"], max_tokens, "{level}: {body}");
            assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": budget}), "{level}: {body}");
            assert!(body.get("temperature").is_none(), "{level}: temperature must be omitted");
        }

        // Explicit max_output_tokens: budget is capped at min(tier, max_tokens - 1).
        let body = build_request(&effort_req(Some("xhigh"), Some(8192)));
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 8191}));
        assert!(body.get("temperature").is_none());
        let body = build_request(&effort_req(Some("xhigh"), Some(32768)));
        assert_eq!(body["max_tokens"], 32768);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 16384}));

        let body = build_request(&effort_req(Some("max"), Some(16384)));
        assert_eq!(body["max_tokens"], 16384);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 16383}));
        let body = build_request(&effort_req(Some("max"), Some(65536)));
        assert_eq!(body["max_tokens"], 65536);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 32768}));

        let body = build_request(&effort_req(Some("ultra"), Some(40000)));
        assert_eq!(body["max_tokens"], 40000);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 39999}));
        let body = build_request(&effort_req(Some("ultrahigh"), Some(65536)));
        assert_eq!(body["max_tokens"], 65536);
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 49152}));

        // Very small explicit max_output_tokens: thinking is skipped as before.
        let body = build_request(&effort_req(Some("xhigh"), Some(1024)));
        assert!(body.get("thinking").is_none());
        assert_eq!(body["temperature"], 0.0);

        // Provider-specific custom levels are not silently ignored: the Messages API has
        // only numeric budgets, so a custom token uses the high thinking tier.
        for custom in ["custom_level", "Very-High", "tier2"] {
            let body = build_request(&effort_req(Some(custom), None));
            assert_eq!(body["max_tokens"], 12288, "{custom}: {body}");
            assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 8192}), "{custom}: {body}");
            assert!(body.get("temperature").is_none(), "{custom}: temperature must be omitted");
        }
        // Explicit "off" (and the "none" alias) stay disabled with the classic default max_tokens.
        for off in ["off", "none"] {
            let body = build_request(&effort_req(Some(off), None));
            assert_eq!(body["max_tokens"], 8192, "{off}: {body}");
            assert_eq!(body["thinking"], json!({"type": "disabled"}), "{off}: {body}");
            assert_eq!(body["temperature"], 0.0, "{off} keeps temperature");
        }
        // Provider default spellings behave like None.
        for default in ["default", "auto"] {
            let body = build_request(&effort_req(Some(default), None));
            assert_eq!(body["max_tokens"], 8192, "{default}: {body}");
            assert!(body.get("thinking").is_none(), "{default}: {body}");
            assert_eq!(body["temperature"], 0.0);
        }
    }

    #[test]
    fn unsigned_reasoning_blocks_are_dropped_only_when_thinking_is_enabled() {
        let history = vec![
            Message::user("hi"),
            Message {
                role: Role::Assistant,
                content: vec![
                    Block::Reasoning { text: "partial".into(), signature: None },
                    Block::Reasoning { text: "signed".into(), signature: Some("sig-1".into()) },
                    Block::Reasoning { text: "empty-sig".into(), signature: Some(String::new()) },
                    Block::text("answer"),
                ],
                usage: None,
            },
        ];
        let req = |effort: Option<&str>| ModelRequest {
            model: "glm-5.3".into(),
            messages: history.clone(),
            tools: vec![],
            max_output_tokens: Some(8192),
            temperature: Some(0.0),
            reasoning_effort: effort.map(str::to_string),
        };
        // Thinking enabled: only signed thinking blocks may be replayed.
        let body = build_request(&req(Some("high")));
        let blocks = body["messages"][1]["content"].as_array().unwrap();
        let kinds: Vec<&str> = blocks.iter().filter_map(|b| b["type"].as_str()).collect();
        assert_eq!(kinds, vec!["thinking", "text"], "{blocks:?}");
        assert_eq!(blocks[0]["thinking"], "signed");
        assert_eq!(blocks[0]["signature"], "sig-1");
        // Provider default / explicitly off: history is replayed as before.
        for effort in [None, Some("off")] {
            let body = build_request(&req(effort));
            let blocks = body["messages"][1]["content"].as_array().unwrap();
            assert_eq!(blocks.iter().filter(|b| b["type"] == "thinking").count(), 3, "{effort:?}: {blocks:?}");
        }
    }

    #[tokio::test]
    async fn bearer_auth_switches_from_x_api_key_to_authorization_header() {
        let req = ModelRequest {
            model: "m".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            max_output_tokens: Some(16),
            temperature: Some(0.0),
            reasoning_effort: None,
        };
        let (base, rx) = capture_unauthorized().await;
        let p = AnthropicProvider::new(&base, "sk-ant-default");
        assert!(p.stream(req.clone(), CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap();
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("x-api-key: sk-ant-default"), "{head}");
        assert!(!lower.contains("authorization:"), "{head}");
        assert!(lower.contains("anthropic-version: 2023-06-01"), "{head}");
        assert!(lower.contains("accept: text/event-stream"), "{head}");
        assert!(lower.contains("user-agent: tea/"), "{head}");

        let (base, rx) = capture_unauthorized().await;
        let p = AnthropicProvider::new(&base, "tok-relay").with_bearer(true);
        assert!(p.stream(req.clone(), CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap();
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer tok-relay"), "{head}");
        assert!(!lower.contains("x-api-key:"), "{head}");
        assert!(lower.contains("anthropic-version: 2023-06-01"), "{head}");
    }

    #[tokio::test]
    async fn opencode_session_header_is_sent_only_when_configured() {
        // The OpenCode Go gateway uses x-opencode-session for routing/caching.
        let (base, rx) = capture_unauthorized().await;
        let p = AnthropicProvider::new(&base, "tok").with_opencode_session(Some("tea-oc-session-1".into()));
        assert!(p.stream(effort_req(None, Some(16)), CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap().to_ascii_lowercase();
        assert!(head.contains("x-opencode-session: tea-oc-session-1"), "{head}");

        // Ordinary relays never see the extra header.
        let (base, rx) = capture_unauthorized().await;
        let p = AnthropicProvider::new(&base, "tok");
        assert!(p.stream(effort_req(None, Some(16)), CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap().to_ascii_lowercase();
        assert!(!head.contains("x-opencode-session"), "{head}");
    }

    #[tokio::test]
    async fn commandcode_session_header_is_sent_only_when_configured() {
        // Command Code gateways reject requests without CommandCode-Session-Id.
        let (base, rx) = capture_unauthorized().await;
        let p = AnthropicProvider::new(&base, "tok").with_commandcode_session(Some("tea-session-1".into()));
        assert!(p.stream(effort_req(None, Some(16)), CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap().to_ascii_lowercase();
        assert!(head.contains("commandcode-session-id: tea-session-1"), "{head}");

        // Ordinary relays never see the extra header.
        let (base, rx) = capture_unauthorized().await;
        let p = AnthropicProvider::new(&base, "tok");
        assert!(p.stream(effort_req(None, Some(16)), CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap().to_ascii_lowercase();
        assert!(!head.contains("commandcode-session-id"), "{head}");
    }
}
