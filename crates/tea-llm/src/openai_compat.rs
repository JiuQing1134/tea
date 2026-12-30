use crate::provider::*;
use crate::sse::{strict_tool_arguments, SseReader};
use crate::utf8::Utf8Stream;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tea_protocol::{Block, FinishReason, Message, Role, Usage};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Build an OpenAI-compatible `/chat/completions` request body for `req`,
/// selecting capabilities from the model id (DeepSeek models replay reasoning,
/// generic compatible models do not).
pub fn build_request(req: &ModelRequest) -> Value {
    build_request_with_caps(req, &crate::caps::openai_compat_caps(&req.model))
}

/// True when a `Role::User` message produces a `"user"` message on the OpenAI
/// wire. A user message that carries only tool results serializes as `"tool"`
/// message(s) and therefore belongs to the current turn, not a new one (the
/// synthetic user message emitted after a tool result that carried images is
/// part of that same tool-result message, so it does not start a new turn).
fn emits_wire_user(m: &Message) -> bool {
    if m.role != Role::User {
        return false;
    }
    let has_tool_results = m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }));
    !has_tool_results || !m.text().trim().is_empty()
}

/// Build an OpenAI-compatible `/chat/completions` request body using `caps`.
///
/// When `caps.reasoning_replay` is enabled (DeepSeek thinking mode), assistant
/// messages positioned after the last user-role message in the serialized
/// message list — i.e. within the current turn, including intermediate
/// tool-call rounds whose tool results serialize as `"tool"` messages — replay
/// their reasoning text as `reasoning_content`. Reasoning from earlier turns
/// (assistant messages before the last user message) is omitted.
pub fn build_request_with_caps(req: &ModelRequest, caps: &ModelCaps) -> Value {
    let replay_from = req.messages.iter().enumerate().rev().find(|(_, m)| emits_wire_user(m)).map(|(i, _)| i + 1).unwrap_or(0);
    let mut messages = Vec::new();
    for (idx, m) in req.messages.iter().enumerate() {
        match m.role {
            Role::System => messages.push(json!({"role": "system", "content": m.text()})),
            Role::User => {
                let tool_results: Vec<&Block> = m.content.iter().filter(|b| matches!(b, Block::ToolResult { .. })).collect();
                if !tool_results.is_empty() {
                    // Images inside a ToolResult cannot live in the text-only `role:
                    // "tool"` message. Keep every tool message byte-identical, then
                    // follow the (contiguous) tool-message run with one user message
                    // per result that carried images, before any remaining user text.
                    let mut image_followups: Vec<Value> = Vec::new();
                    for b in tool_results {
                        if let Block::ToolResult { call_id, content, .. } = b {
                            let c = content.iter().filter_map(|x| x.as_text()).collect::<Vec<_>>().join("");
                            messages.push(json!({"role": "tool", "tool_call_id": call_id, "content": c}));
                            let images: Vec<(&str, &str)> = content
                                .iter()
                                .filter_map(|b| match b {
                                    Block::Image { media_type, data } if !data.is_empty() => Some((media_type.as_str(), data.as_str())),
                                    _ => None,
                                })
                                .collect();
                            if !images.is_empty() {
                                let mut parts: Vec<Value> = Vec::with_capacity(images.len() + 1);
                                parts.push(json!({"type": "text", "text": format!("[images attached from tool result {call_id}]")}));
                                for (media_type, data) in images {
                                    parts.push(json!({
                                        "type": "image_url",
                                        "image_url": {"url": format!("data:{media_type};base64,{data}")}
                                    }));
                                }
                                image_followups.push(json!({"role": "user", "content": parts}));
                            }
                        }
                    }
                    messages.extend(image_followups);
                    let rest = m.text();
                    if !rest.trim().is_empty() {
                        messages.push(json!({"role": "user", "content": rest}));
                    }
                } else {
                    let images: Vec<(&str, &str)> = m
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            Block::Image { media_type, data } if !data.is_empty() => Some((media_type.as_str(), data.as_str())),
                            _ => None,
                        })
                        .collect();
                    if images.is_empty() {
                        messages.push(json!({"role": "user", "content": m.text()}));
                    } else {
                        // Multimodal user message: text part (when non-empty) + one
                        // `image_url` data URL per inline image. Plain text-only user
                        // messages keep the simple string content shape.
                        let mut parts: Vec<Value> = Vec::with_capacity(images.len() + 1);
                        let text = m.text();
                        if !text.is_empty() {
                            parts.push(json!({"type": "text", "text": text}));
                        }
                        for (media_type, data) in images {
                            parts.push(json!({
                                "type": "image_url",
                                "image_url": {"url": format!("data:{media_type};base64,{data}")}
                            }));
                        }
                        messages.push(json!({"role": "user", "content": parts}));
                    }
                }
            }
            Role::Assistant => {
                let text = m.text();
                let calls: Vec<Value> = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        Block::ToolCall { id, name, arguments } => Some(json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": arguments.to_string()}
                        })),
                        _ => None,
                    })
                    .collect();
                let reasoning = if caps.reasoning_replay && idx >= replay_from {
                    m.content
                        .iter()
                        .filter_map(|b| match b {
                            Block::Reasoning { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("")
                } else {
                    String::new()
                };
                let mut msg = if calls.is_empty() {
                    json!({"role": "assistant", "content": text})
                } else {
                    let content = if text.is_empty() { Value::Null } else { json!(text) };
                    json!({"role": "assistant", "content": content, "tool_calls": calls})
                };
                if !reasoning.is_empty() {
                    msg["reasoning_content"] = json!(reasoning);
                }
                messages.push(msg);
            }
        }
    }
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true}
    });
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {"name": t.name, "description": t.description, "parameters": t.schema}
                    })
                })
                .collect(),
        );
    }
    if let Some(m) = req.max_output_tokens {
        body["max_tokens"] = json!(m);
    }
    // OpenAI-compatible reasoning-effort control: `none` disables reasoning on
    // models that support it; any other normalized level (`minimal`, `low`,
    // `medium`, `high`, `xhigh`, `max`, `ultra`, provider-specific custom
    // levels) is forwarded verbatim. Reasoning models reject a non-default
    // `temperature`, so omit it while reasoning is explicitly requested
    // (mirrors the Anthropic thinking path).
    let mut reasoning_requested = false;
    if let Some(effort) = req.reasoning_effort.as_deref() {
        match effort {
            "off" | "none" => body["reasoning_effort"] = json!("none"),
            other => {
                body["reasoning_effort"] = json!(other);
                reasoning_requested = true;
            }
        }
    }
    if !reasoning_requested {
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
    }
    body
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    args: String,
    started: bool,
}

/// Accumulates OpenAI stream chunks into canonical events (unit-testable without HTTP).
#[derive(Default)]
pub struct OpenAiStreamState {
    pending: HashMap<u64, PendingCall>,
    finished: bool,
}

impl OpenAiStreamState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn feed_chunk(&mut self, data: &str) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let t = data.trim();
        if t.is_empty() {
            return out;
        }
        if t == "[DONE]" {
            if self.finished {
                return out;
            }
            out.extend(self.flush_calls(true));
            out.push(StreamEvent::Finish { reason: FinishReason::Stop, raw: Some("[DONE]".into()) });
            self.finished = true;
            return out;
        }
        let Ok(v) = serde_json::from_str::<Value>(t) else { return out };
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            out.push(StreamEvent::Usage { usage: parse_usage(u) });
        }
        if let Some(choices) = v.get("choices").and_then(|c| c.as_array()) {
            for ch in choices {
                if let Some(d) = ch.get("delta") {
                    if let Some(s) = d.get("content").and_then(|x| x.as_str()) {
                        if !s.is_empty() {
                            out.push(StreamEvent::text(s));
                        }
                    }
                    if let Some(s) = d.get("reasoning_content").and_then(|x| x.as_str()).or_else(|| d.get("reasoning").and_then(|x| x.as_str())) {
                        if !s.is_empty() {
                            out.push(StreamEvent::ReasoningDelta { text: s.to_string() });
                        }
                    }
                    if let Some(calls) = d.get("tool_calls").and_then(|x| x.as_array()) {
                        for tc in calls {
                            let idx = tc.get("index").and_then(|x| x.as_u64()).unwrap_or(0);
                            let entry = self.pending.entry(idx).or_insert_with(|| PendingCall {
                                id: format!("call_{idx}"),
                                name: String::new(),
                                args: String::new(),
                                started: false,
                            });
                            if let Some(id) = tc.get("id").and_then(|x| x.as_str()) {
                                if !id.is_empty() {
                                    entry.id = id.to_string();
                                }
                            }
                            if let Some(f) = tc.get("function") {
                                if let Some(n) = f.get("name").and_then(|x| x.as_str()) {
                                    if !n.is_empty() {
                                        entry.name = n.to_string();
                                    }
                                }
                                if let Some(a) = f.get("arguments").and_then(|x| x.as_str()) {
                                    entry.args.push_str(a);
                                }
                            }
                            if !entry.started && !entry.name.is_empty() {
                                entry.started = true;
                                out.push(StreamEvent::ToolCallStart { id: entry.id.clone(), name: entry.name.clone() });
                            }
                        }
                    }
                }
                if let Some(fr) = ch.get("finish_reason").and_then(|x| x.as_str()) {
                    if !fr.is_empty() {
                        // A `length`/filter termination is not permission to
                        // execute a partially generated tool call.
                        let allow_calls = !matches!(fr, "length" | "content_filter");
                        out.extend(self.flush_calls(allow_calls));
                        out.push(StreamEvent::Finish { reason: map_finish(fr), raw: Some(fr.to_string()) });
                        self.finished = true;
                    }
                }
            }
        }
        out
    }

    /// Called at stream end: flush remaining calls + synthesize a Finish if needed.
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let mut out = self.flush_calls(true);
        out.push(StreamEvent::Finish { reason: FinishReason::Stop, raw: None });
        self.finished = true;
        out
    }

    fn flush_calls(&mut self, allow_calls: bool) -> Vec<StreamEvent> {
        let mut keys: Vec<u64> = self.pending.keys().copied().collect();
        keys.sort_unstable();
        let mut out = Vec::new();
        for k in keys {
            if let Some(p) = self.pending.remove(&k) {
                if allow_calls {
                    let arguments = strict_tool_arguments(&p.args);
                    out.push(StreamEvent::tool_call_done(p.id, p.name, arguments));
                }
            }
        }
        out
    }
}

fn map_finish(raw: &str) -> FinishReason {
    match raw {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "tool_calls" | "function_call" => FinishReason::ToolCalls,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

fn parse_usage(u: &Value) -> Usage {
    let prompt_total = u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    let reported_hit =
        u.get("prompt_cache_hit_tokens").and_then(|x| x.as_u64()).or_else(|| u.pointer("/prompt_tokens_details/cached_tokens").and_then(|x| x.as_u64()));
    let reported_miss = u.get("prompt_cache_miss_tokens").and_then(|x| x.as_u64());

    // OpenAI/DeepSeek `prompt_tokens` already includes cached and uncached
    // input. Normalize the canonical Usage fields to be disjoint:
    //   prompt_total == input_tokens + cache_read_tokens + cache_creation_tokens
    // OpenAI-compatible cache misses are ordinary uncached input, not cache
    // creation, so `cache_creation_tokens` stays zero here.
    let cache_read = match (reported_hit, reported_miss) {
        (Some(hit), _) => hit.min(prompt_total),
        (None, Some(miss)) => prompt_total.saturating_sub(miss.min(prompt_total)),
        (None, None) => 0,
    };
    let input_tokens = prompt_total.saturating_sub(cache_read);
    Usage {
        input_tokens,
        output_tokens: u.get("completion_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        cache_read_tokens: cache_read,
        cache_creation_tokens: 0,
    }
}

/// OpenAI-compatible provider (DeepSeek primary; also parses GPT / other compatible models).
pub struct OpenAiCompatProvider {
    base_url: String,
    api_key: String,
    /// `CommandCode-Session-Id` value: `Some` only for the Command Code gateway,
    /// which rejects requests without a stable per-conversation session id.
    commandcode_session: Option<String>,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(600))
            .connect_timeout(Duration::from_secs(20))
            // Drop pooled keep-alive connections that may have been closed by
            // a relay/NAT while idle instead of reusing a dead socket.
            .pool_idle_timeout(Some(Duration::from_secs(10)))
            .tcp_keepalive(Some(Duration::from_secs(30)))
            // Never let a redirect downgrade HTTPS to plaintext or move the
            // bearer credential to another origin implicitly.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("tea/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        let commandcode_session = crate::provider::commandcode_session_id_for(&base_url);
        Self { base_url, api_key: api_key.into(), commandcode_session, client }
    }

    /// Override the `CommandCode-Session-Id` header value (`None` disables it).
    pub fn with_commandcode_session(mut self, session: Option<String>) -> Self {
        self.commandcode_session = session;
        self
    }

    pub fn from_env() -> Self {
        let base_url = std::env::var("TEA_BASE_URL").unwrap_or_else(|_| "https://api.deepseek.com".into());
        let api_key = std::env::var("TEA_API_KEY").or_else(|_| std::env::var("DEEPSEEK_API_KEY")).unwrap_or_default();
        Self::new(base_url, api_key)
    }
}

#[async_trait]
impl Provider for OpenAiCompatProvider {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
        crate::models::validate_base_url(&self.base_url).map_err(LlmError::BadRequest)?;
        let url = format!("{}/chat/completions", self.base_url);
        let caps = self.capabilities(&req.model);
        let body = build_request_with_caps(&req, &caps);
        if cancel.is_cancelled() {
            return Err(crate::cancelled_error());
        }
        // Race the HTTP connect/response wait against cancellation so Stop
        // takes effect immediately instead of waiting for the response or the
        // client timeout.
        let mut http = self.client.post(&url).bearer_auth(&self.api_key).header("content-type", "application/json").header("accept", "text/event-stream");
        if let Some(session) = &self.commandcode_session {
            http = http.header(crate::provider::COMMANDCODE_SESSION_HEADER, session);
        }
        let send = http.json(&body).send();
        let resp = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(crate::cancelled_error()),
            r = send => r.map_err(|e| transport_or_timeout(&e))?,
        };
        let status = resp.status();
        if !status.is_success() {
            let text = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(crate::cancelled_error()),
                t = resp.text() => t.unwrap_or_default(),
            };
            return Err(classify_http_status(status.as_u16(), &text));
        }
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, LlmError>>(256);
        tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut reader = SseReader::new();
            let mut state = OpenAiStreamState::new();
            let mut utf8 = Utf8Stream::new();
            let mut done = false;
            loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(crate::cancelled_error())).await;
                        return;
                    }
                    chunk = stream.next() => {
                        match chunk {
                            None => break,
                            Some(Err(e)) => {
                                let _ = tx.send(Err(transport_or_timeout(&e))).await;
                                return;
                            }
                            Some(Ok(bytes)) => {
                                let s = utf8.push(&bytes);
                                for (_name, data) in reader.feed(&s) {
                                    for ev in state.feed_chunk(&data) {
                                        if tx.send(Ok(ev)).await.is_err() {
                                            return;
                                        }
                                    }
                                    if data.trim() == "[DONE]" {
                                        done = true;
                                        break;
                                    }
                                }
                                if done {
                                    break;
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
            for (_name, data) in frames {
                for ev in state.feed_chunk(&data) {
                    let _ = tx.send(Ok(ev)).await;
                }
                if data.trim() == "[DONE]" {
                    done = true;
                }
            }
            if !done && !state.is_finished() {
                let _ = tx.send(Err(LlmError::Transport("provider stream ended before finish_reason or [DONE]".into()))).await;
                return;
            }
            if !done && state.is_finished() {
                // Some OpenAI-compatible relays omit [DONE] after a complete
                // finish_reason. In that case state.feed_chunk already flushed
                // the calls and emitted Finish; nothing else is synthesized.
            }
        });
        Ok(stream_from_receiver(rx))
    }

    fn capabilities(&self, model: &str) -> ModelCaps {
        crate::caps::openai_compat_caps(model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tea_protocol::{Message, ToolSpec};

    #[test]
    fn request_shape() {
        let req = ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("hi"),
                Message::assistant(vec![Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({"path": "a"}) }]),
                Message::user_blocks(vec![Block::ToolResult { call_id: "c1".into(), content: vec![Block::text("ok")], is_error: false }]),
            ],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "read file".into(),
                schema: json!({"type": "object"}),
                read_only: true,
                parallel_safe: true,
                irreversible: false,
            }],
            max_output_tokens: Some(1024),
            temperature: Some(0.0),
            reasoning_effort: None,
        };
        let body = build_request(&req);
        assert_eq!(body["model"], "deepseek-chat");
        assert_eq!(body["stream"], true);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][2]["tool_calls"][0]["function"]["name"], "read");
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_call_id"], "c1");
        assert_eq!(body["tools"][0]["function"]["name"], "read");
        assert_eq!(body["max_tokens"], 1024);
    }

    #[test]
    fn user_image_blocks_serialize_as_openai_content_parts() {
        let req = ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("plain text stays a string"),
                Message::user_blocks(vec![
                    Block::text("look"),
                    Block::Image { media_type: "image/jpeg".into(), data: "QUJD".into() },
                    Block::Image { media_type: "image/png".into(), data: "REVG".into() },
                ]),
                Message::user_blocks(vec![Block::Image { media_type: "image/png".into(), data: "WFla".into() }]),
            ],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request(&req);
        // Plain user message keeps the simple string `content` shape.
        assert_eq!(body["messages"][1]["content"], "plain text stays a string");
        let parts = body["messages"][2]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], json!({"type": "text", "text": "look"}));
        assert_eq!(parts[1], json!({"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,QUJD"}}));
        assert_eq!(parts[2], json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,REVG"}}));
        // Image-only message: no empty text part.
        let only = body["messages"][3]["content"].as_array().unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0]["type"], "image_url");
    }

    #[test]
    fn tool_result_images_produce_followup_user_message() {
        let req = ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("look at the screen"),
                Message::assistant(vec![Block::ToolCall { id: "c1".into(), name: "computer".into(), arguments: json!({"action": "screenshot"}) }]),
                Message::user_blocks(vec![Block::ToolResult {
                    call_id: "c1".into(),
                    content: vec![Block::text("screenshot saved"), Block::Image { media_type: "image/png".into(), data: "QUJD".into() }],
                    is_error: false,
                }]),
            ],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request(&req);
        let msgs = body["messages"].as_array().unwrap();
        // system, user, assistant, tool (text-only), follow-up user with the image.
        assert_eq!(msgs.len(), 5, "{body}");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "c1");
        assert_eq!(msgs[3]["content"], "screenshot saved");
        assert_eq!(msgs[4]["role"], "user");
        let parts = msgs[4]["content"].as_array().expect("follow-up user content parts");
        assert_eq!(parts.len(), 2, "{:?}", msgs[4]);
        assert_eq!(parts[0], json!({"type": "text", "text": "[images attached from tool result c1]"}));
        assert_eq!(parts[1], json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}}));

        // Text-only tool results keep the exact same wire shape: no follow-up message.
        let req_plain = ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![
                Message::user("hi"),
                Message::assistant(vec![Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({"path": "a"}) }]),
                Message::user_blocks(vec![Block::ToolResult { call_id: "c1".into(), content: vec![Block::text("ok")], is_error: false }]),
            ],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let plain = build_request(&req_plain);
        assert_eq!(plain["messages"].as_array().unwrap().len(), 3, "{plain}");
        assert_eq!(plain["messages"][2], json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}));

        // Batch of two tool results with images plus trailing user text: all tool
        // messages stay contiguous, then one image follow-up per result, then text.
        let req_batch = ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![
                Message::user("hi"),
                Message::assistant(vec![
                    Block::ToolCall { id: "c1".into(), name: "computer".into(), arguments: json!({}) },
                    Block::ToolCall { id: "c2".into(), name: "computer".into(), arguments: json!({}) },
                ]),
                Message::user_blocks(vec![
                    Block::ToolResult {
                        call_id: "c1".into(),
                        content: vec![Block::text("one"), Block::Image { media_type: "image/png".into(), data: "QUJD".into() }],
                        is_error: false,
                    },
                    Block::ToolResult {
                        call_id: "c2".into(),
                        content: vec![Block::text("two"), Block::Image { media_type: "image/jpeg".into(), data: "REVG".into() }],
                        is_error: false,
                    },
                    Block::text("extra note"),
                ]),
            ],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_request(&req_batch);
        let msgs = body["messages"].as_array().unwrap();
        let roles: Vec<&str> = msgs.iter().filter_map(|m| m["role"].as_str()).collect();
        assert_eq!(roles, vec!["user", "assistant", "tool", "tool", "user", "user", "user"], "{body}");
        assert_eq!(msgs[2]["content"], "one");
        assert_eq!(msgs[3]["content"], "two");
        assert_eq!(msgs[4]["content"][0]["text"], "[images attached from tool result c1]");
        assert_eq!(msgs[4]["content"][1]["image_url"]["url"], "data:image/png;base64,QUJD");
        assert_eq!(msgs[5]["content"][0]["text"], "[images attached from tool result c2]");
        assert_eq!(msgs[5]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,REVG");
        assert_eq!(msgs[6]["content"], "extra note");
    }

    #[test]
    fn stream_text_tool_usage() {
        let mut st = OpenAiStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"content":"Hel"}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"content":"lo"}}]}"#));
        evs.extend(st.feed_chunk(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read","arguments":"{\"path\":"}}]}}]}"#,
        ));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#));
        evs.extend(
            st.feed_chunk(r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"prompt_cache_hit_tokens":6,"prompt_cache_miss_tokens":4}}"#),
        );
        evs.extend(st.feed_chunk("[DONE]"));

        let text: String = evs
            .iter()
            .filter_map(|e| match e {
                StreamEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello");
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { name, arguments, .. } if name == "read" && arguments["path"] == "a.txt")));
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::Usage { usage }
                if usage.input_tokens == 4
                    && usage.cache_read_tokens == 6
                    && usage.cache_creation_tokens == 0
                    && usage.total_input() == 10
        )));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::ToolCalls, .. })));
    }

    #[test]
    fn malformed_tool_json_is_marked_and_length_drops_partial_calls() {
        let mut st = OpenAiStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_bad","function":{"name":"write","arguments":"{\"path\":\"a.txt\",\"content\":\"half"}}]}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#));
        let done = evs
            .iter()
            .find_map(|e| match e {
                StreamEvent::ToolCallDone { arguments, .. } => Some(arguments),
                _ => None,
            })
            .expect("call event");
        assert!(done.get(crate::sse::INVALID_TOOL_ARGUMENTS_KEY).and_then(Value::as_str).is_some());
        assert!(done.get("content").is_none(), "partial content must never be executable");

        let mut length = OpenAiStreamState::new();
        let mut out = Vec::new();
        out.extend(length.feed_chunk(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_cut","function":{"name":"shell","arguments":"{\"command\":\"echo hi"}}]}}]}"#,
        ));
        out.extend(length.feed_chunk(r#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#));
        assert!(!out.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { .. })));
        assert!(out.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::Length, .. })));
    }

    #[tokio::test]
    async fn unexpected_clean_eof_is_a_retryable_transport_error() {
        use futures_util::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req).await;
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(body.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        });
        let provider = OpenAiCompatProvider::new(format!("http://{addr}"), "test");
        let req = ModelRequest {
            model: "deepseek-flash".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
            reasoning_effort: None,
        };
        let mut stream = provider.stream(req, tokio_util::sync::CancellationToken::new()).await.unwrap();
        assert!(matches!(stream.next().await, Some(Ok(StreamEvent::TextDelta { .. }))));
        let err = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(err, LlmError::Transport(_)), "{err:?}");
        assert!(err.retryable());
        server.await.unwrap();
    }

    #[test]
    fn openai_usage_fields_are_disjoint_and_sum_to_prompt_tokens() {
        let deepseek = parse_usage(&json!({
            "prompt_tokens": 100,
            "completion_tokens": 7,
            "prompt_cache_hit_tokens": 80,
            "prompt_cache_miss_tokens": 20
        }));
        assert_eq!(deepseek.input_tokens, 20);
        assert_eq!(deepseek.cache_read_tokens, 80);
        assert_eq!(deepseek.cache_creation_tokens, 0);
        assert_eq!(deepseek.total_input(), 100);

        let openai = parse_usage(&json!({
            "prompt_tokens": 100,
            "prompt_tokens_details": {"cached_tokens": 65}
        }));
        assert_eq!(openai.input_tokens, 35);
        assert_eq!(openai.cache_read_tokens, 65);
        assert_eq!(openai.total_input(), 100);

        let only_miss = parse_usage(&json!({
            "prompt_tokens": 50,
            "prompt_cache_miss_tokens": 15
        }));
        assert_eq!(only_miss.input_tokens, 15);
        assert_eq!(only_miss.cache_read_tokens, 35);
        assert_eq!(only_miss.total_input(), 50);
    }

    fn reasoning_req(model: &str) -> ModelRequest {
        ModelRequest {
            model: model.into(),
            messages: vec![
                Message::system("sys"),
                Message::user("turn one"),
                Message::assistant(vec![Block::Reasoning { text: "old thought".into(), signature: None }, Block::text("old answer")]),
                Message::user("turn two"),
                // Intermediate tool-call round within the current turn: the
                // tool result is a Role::User message carrying only ToolResult
                // blocks, which serializes as a "tool" message (same turn).
                Message::assistant(vec![
                    Block::Reasoning { text: "think 1".into(), signature: None },
                    Block::Reasoning { text: " more".into(), signature: None },
                    Block::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({"path": "a"}) },
                ]),
                Message::user_blocks(vec![Block::ToolResult { call_id: "c1".into(), content: vec![Block::text("ok")], is_error: false }]),
                Message::assistant(vec![Block::Reasoning { text: "think 2".into(), signature: None }, Block::text("final")]),
            ],
            tools: vec![],
            max_output_tokens: Some(256),
            temperature: None,
            reasoning_effort: None,
        }
    }

    #[test]
    fn reasoning_effort_maps_to_openai_field() {
        let mut req = reasoning_req("deepseek-chat");
        let body = build_request(&req);
        assert!(body.get("reasoning_effort").is_none(), "None must not send reasoning_effort");

        for level in ["minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh", "custom_level"] {
            req.reasoning_effort = Some(level.to_string());
            let body = build_request(&req);
            assert_eq!(body["reasoning_effort"], level, "level {level} must be forwarded verbatim");
        }
        for off in ["off", "none"] {
            req.reasoning_effort = Some(off.to_string());
            let body = build_request(&req);
            assert_eq!(body["reasoning_effort"], "none", "{off} maps to wire name none");
        }

        // Reasoning models reject a non-default temperature: omit it while a
        // reasoning level is requested, keep it for None / "off".
        let mut req = reasoning_req("gpt-5");
        req.temperature = Some(0.0);
        for level in ["low", "high", "xhigh", "max", "ultra", "ultrahigh"] {
            req.reasoning_effort = Some(level.into());
            let body = build_request(&req);
            assert_eq!(body["reasoning_effort"], level);
            assert!(body.get("temperature").is_none(), "temperature must be omitted with reasoning_effort {level}: {body}");
        }
        req.reasoning_effort = None;
        let body = build_request(&req);
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["temperature"], 0.0);
        for off in ["off", "none"] {
            req.reasoning_effort = Some(off.into());
            let body = build_request(&req);
            assert_eq!(body["reasoning_effort"], "none");
            assert_eq!(body["temperature"], 0.0, "{off} keeps temperature");
        }
    }

    #[test]
    fn reasoning_content_replayed_only_within_current_turn() {
        let req = reasoning_req("deepseek-reasoner");
        let body = build_request(&req);
        let msgs = body["messages"].as_array().unwrap();
        // 0 system, 1 user "turn one", 2 assistant old, 3 user "turn two",
        // 4 assistant think 1 (tool_calls), 5 tool result, 6 assistant think 2.
        assert_eq!(msgs.len(), 7);
        assert_eq!(msgs[2]["role"], "assistant");
        assert!(msgs[2].get("reasoning_content").is_none(), "earlier turn reasoning must be omitted");
        assert_eq!(msgs[4]["role"], "assistant");
        assert_eq!(msgs[4]["reasoning_content"], "think 1 more");
        assert_eq!(msgs[4]["tool_calls"][0]["id"], "c1");
        assert_eq!(msgs[5]["role"], "tool");
        assert_eq!(msgs[5]["tool_call_id"], "c1");
        assert_eq!(msgs[6]["role"], "assistant");
        assert_eq!(msgs[6]["reasoning_content"], "think 2");
        assert_eq!(msgs[6]["content"], "final");
    }

    #[test]
    fn reasoning_replay_is_gated_by_capabilities() {
        // Non-DeepSeek OpenAI-compatible models use generic caps (replay off).
        let req = reasoning_req("gpt-4o");
        let body = build_request(&req);
        assert!(body["messages"].as_array().unwrap().iter().all(|m| m.get("reasoning_content").is_none()));
        let generic = build_request_with_caps(&reasoning_req("deepseek-reasoner"), &crate::caps::generic_openai_caps());
        assert!(generic["messages"].as_array().unwrap().iter().all(|m| m.get("reasoning_content").is_none()));
        // DeepSeek caps replay reasoning in the current turn.
        let ds = build_request_with_caps(&reasoning_req("deepseek-chat"), &crate::caps::deepseek_caps());
        assert_eq!(ds["messages"][4]["reasoning_content"], "think 1 more");
    }

    #[test]
    fn provider_capabilities_select_reasoning_profile() {
        let p = OpenAiCompatProvider::new("http://127.0.0.1:1", "k");
        assert!(p.capabilities("deepseek-chat").reasoning_replay);
        assert_eq!(p.capabilities("deepseek-chat").context_window, Some(128_000));
        assert!(!p.capabilities("gpt-4o").reasoning_replay);
    }

    #[tokio::test]
    async fn commandcode_session_header_is_sent_only_when_configured() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn capture() -> (String, tokio::sync::oneshot::Receiver<String>) {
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
        let req = || ModelRequest {
            model: "deepseek/deepseek-v4.1-flash".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            max_output_tokens: Some(16),
            temperature: None,
            reasoning_effort: None,
        };

        let (base, rx) = capture().await;
        let p = OpenAiCompatProvider::new(&base, "tok").with_commandcode_session(Some("tea-session-1".into()));
        assert!(p.stream(req(), tokio_util::sync::CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap().to_ascii_lowercase();
        assert!(head.contains("commandcode-session-id: tea-session-1"), "{head}");

        let (base, rx) = capture().await;
        let p = OpenAiCompatProvider::new(&base, "tok");
        assert!(p.stream(req(), tokio_util::sync::CancellationToken::new()).await.is_err());
        let head = rx.await.unwrap().to_ascii_lowercase();
        assert!(!head.contains("commandcode-session-id"), "{head}");
    }
}
