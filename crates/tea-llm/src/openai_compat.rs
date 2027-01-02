use crate::provider::*;
use crate::refused::Refusals;
use crate::sse::{strict_tool_arguments, SseReader};
use crate::utf8::Utf8Stream;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::borrow::Cow;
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
                // Nothing may be left of a reply that was stopped while the
                // model was thinking. Providers refuse such a message.
                if calls.is_empty() && text.trim().is_empty() {
                    continue;
                }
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

struct PendingCall {
    index: u64,
    id: String,
    name: String,
    args: String,
    started: bool,
}

#[derive(Deserialize)]
struct WireChunk<'a> {
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default, borrow)]
    choices: Option<Vec<WireChoice<'a>>>,
}

#[derive(Deserialize)]
struct WireChoice<'a> {
    #[serde(default, borrow)]
    delta: Option<WireDelta<'a>>,
    #[serde(default, borrow)]
    finish_reason: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct WireDelta<'a> {
    #[serde(default, borrow)]
    content: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    reasoning_content: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    reasoning: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    tool_calls: Option<Vec<WireToolCall<'a>>>,
}

#[derive(Deserialize)]
struct WireToolCall<'a> {
    #[serde(default)]
    index: Option<u64>,
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    function: Option<WireFunction<'a>>,
}

#[derive(Deserialize)]
struct WireFunction<'a> {
    #[serde(default, borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    arguments: Option<Cow<'a, str>>,
}

/// Accumulates OpenAI stream chunks into canonical events (unit-testable without HTTP).
#[derive(Default)]
pub struct OpenAiStreamState {
    pending: Vec<PendingCall>,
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
        self.feed_event("", data)
    }

    fn feed_event(&mut self, name: &str, data: &str) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let t = data.trim();
        if name == "error" {
            return self.fail("error");
        }
        if t.is_empty() || matches!(name, "ping" | "keepalive") {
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
        let Ok(v) = serde_json::from_str::<WireChunk<'_>>(t) else { return self.fail("invalid_chunk") };
        if let Some(u) = v.usage.as_ref().filter(|u| u.is_object()) {
            out.push(StreamEvent::Usage { usage: parse_usage(u) });
        }
        // A relay can report an upstream failure inside a successful HTTP
        // response. Process it before any choice can release pending calls.
        if v.error.is_some() {
            out.extend(self.fail("error"));
            return out;
        }
        if self.finished {
            return out; // A usage-only chunk may follow finish_reason.
        }
        for ch in v.choices.unwrap_or_default() {
            if let Some(d) = ch.delta {
                if let Some(s) = d.content {
                    if !s.is_empty() {
                        out.push(StreamEvent::text(s.into_owned()));
                    }
                }
                if let Some(s) = d.reasoning_content.or(d.reasoning) {
                    if !s.is_empty() {
                        out.push(StreamEvent::ReasoningDelta { text: s.into_owned() });
                    }
                }
                for tc in d.tool_calls.unwrap_or_default() {
                    let entry = self.call_of(&tc);
                    if let Some(id) = tc.id {
                        if !id.is_empty() {
                            entry.id = id.into_owned();
                        }
                    }
                    if let Some(f) = tc.function {
                        if let Some(n) = f.name {
                            if !n.is_empty() {
                                entry.name = n.into_owned();
                            }
                        }
                        if let Some(a) = f.arguments {
                            entry.args.push_str(a.as_ref());
                        }
                    }
                    if !entry.started && !entry.name.is_empty() {
                        entry.started = true;
                        out.push(StreamEvent::ToolCallStart { id: entry.id.clone(), name: entry.name.clone() });
                    }
                }
            }
            if let Some(fr) = ch.finish_reason {
                if !fr.is_empty() {
                    let reason = map_finish(fr.as_ref());
                    out.extend(self.flush_calls(matches!(reason, FinishReason::Stop | FinishReason::ToolCalls)));
                    out.push(StreamEvent::Finish { reason, raw: Some(fr.into_owned()) });
                    self.finished = true;
                    break;
                }
            }
        }
        out
    }

    /// The call that a piece belongs to. The index tells. But some providers
    /// leave it out, and some count every call as the first: then another id
    /// begins another call.
    fn call_of(&mut self, piece: &WireToolCall<'_>) -> &mut PendingCall {
        let id = piece.id.as_deref().filter(|id| !id.is_empty());
        let named = piece.function.as_ref().and_then(|function| function.name.as_deref()).is_some_and(|name| !name.is_empty());
        let found = match (piece.index, id) {
            (Some(index), _) => self.pending.iter().rposition(|call| call.index == index),
            (None, Some(id)) => self.pending.iter().rposition(|call| call.id == id),
            (None, None) => self.pending.len().checked_sub(1),
        };
        // An id alone proves nothing, there are providers with a new one for
        // every piece. But no call gets its name twice.
        let another = |call: &PendingCall| named && !call.name.is_empty() && id != Some(call.id.as_str()) && (id.is_some() || piece.index.is_none());
        let at = found.filter(|&at| !another(&self.pending[at])).unwrap_or_else(|| {
            let index = piece.index.unwrap_or_else(|| self.pending.iter().map(|call| call.index + 1).max().unwrap_or(0));
            self.pending.push(PendingCall { index, id: format!("call_{index}"), name: String::new(), args: String::new(), started: false });
            self.pending.len() - 1
        });
        &mut self.pending[at]
    }

    fn fail(&mut self, reason: &str) -> Vec<StreamEvent> {
        self.pending.clear();
        self.finished = true;
        vec![StreamEvent::Finish { reason: FinishReason::Error, raw: Some(reason.to_string()) }]
    }

    /// An EOF without an explicit terminal frame cannot complete a tool call.
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.fail("unexpected_eof")
    }

    async fn publish_frame(&mut self, name: &str, data: &str, tx: &mpsc::Sender<Result<StreamEvent, LlmError>>) -> bool {
        for event in self.feed_event(name, data) {
            let failed = matches!(event, StreamEvent::Finish { reason: FinishReason::Error, .. });
            if tx.send(Ok(event)).await.is_err() || failed {
                return false;
            }
        }
        data.trim() != "[DONE]"
    }

    fn flush_calls(&mut self, allow_calls: bool) -> Vec<StreamEvent> {
        let mut calls = std::mem::take(&mut self.pending);
        calls.sort_by_key(|call| call.index);
        calls.retain(|_| allow_calls);
        calls.into_iter().map(|call| StreamEvent::tool_call_done(call.id, call.name, strict_tool_arguments(&call.args))).collect()
    }
}

fn map_finish(raw: &str) -> FinishReason {
    match raw {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "tool_calls" | "function_call" => FinishReason::ToolCalls,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Error,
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
    refusals: Refusals,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let client = streaming_client(LONGEST_SILENCE);
        let commandcode_session = crate::provider::commandcode_session_id_for(&base_url);
        Self { base_url, api_key: api_key.into(), commandcode_session, refusals: Refusals::default(), client }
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
        let mut body = build_request_with_caps(&req, &caps);
        if cancel.is_cancelled() {
            return Err(crate::cancelled_error());
        }
        let resp = loop {
            self.refusals.apply(&mut body);
            let mut http = self.client.post(&url).bearer_auth(&self.api_key).header("content-type", "application/json").header("accept", "text/event-stream");
            if let Some(session) = &self.commandcode_session {
                http = http.header(crate::provider::COMMANDCODE_SESSION_HEADER, session);
            }
            match send(http.json(&body), &cancel).await? {
                Ok(resp) => break resp,
                Err((400, error)) if self.refusals.learn(&body, &error) => {}
                Err((status, error)) => return Err(classify_http_status(status, &error)),
            }
        };
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, LlmError>>(256);
        tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut reader = SseReader::new();
            let mut state = OpenAiStreamState::new();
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
                                for (name, data) in reader.feed(&s) {
                                    if !state.publish_frame(&name, &data, &tx).await {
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
            for (name, data) in frames {
                if !state.publish_frame(&name, &data, &tx).await {
                    return;
                }
            }
            // Some relays omit [DONE] after a complete finish_reason.
            if !state.is_finished() {
                let _ = tx.send(Err(LlmError::Transport("provider stream ended before finish_reason or [DONE]".into()))).await;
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
