use crate::provider::*;
use crate::sse::{close_truncated_json, SseReader};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tessera_protocol::{Block, FinishReason, Role, Usage};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Build an OpenAI-compatible `/chat/completions` request body.
pub fn build_request(req: &ModelRequest) -> Value {
    let mut messages = Vec::new();
    for m in &req.messages {
        match m.role {
            Role::System => messages.push(json!({"role": "system", "content": m.text()})),
            Role::User => {
                let tool_results: Vec<&Block> = m
                    .content
                    .iter()
                    .filter(|b| matches!(b, Block::ToolResult { .. }))
                    .collect();
                if !tool_results.is_empty() {
                    for b in tool_results {
                        if let Block::ToolResult { call_id, content, .. } = b {
                            let c = content
                                .iter()
                                .filter_map(|x| x.as_text())
                                .collect::<Vec<_>>()
                                .join("");
                            messages.push(json!({"role": "tool", "tool_call_id": call_id, "content": c}));
                        }
                    }
                    let rest = m.text();
                    if !rest.trim().is_empty() {
                        messages.push(json!({"role": "user", "content": rest}));
                    }
                } else {
                    messages.push(json!({"role": "user", "content": m.text()}));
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
                if calls.is_empty() {
                    messages.push(json!({"role": "assistant", "content": text}));
                } else {
                    let content = if text.is_empty() { Value::Null } else { json!(text) };
                    messages.push(json!({"role": "assistant", "content": content, "tool_calls": calls}));
                }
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
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t);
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
            out.extend(self.flush_calls());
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
                    if let Some(s) = d
                        .get("reasoning_content")
                        .and_then(|x| x.as_str())
                        .or_else(|| d.get("reasoning").and_then(|x| x.as_str()))
                    {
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
                                out.push(StreamEvent::ToolCallStart {
                                    id: entry.id.clone(),
                                    name: entry.name.clone(),
                                });
                            }
                        }
                    }
                }
                if let Some(fr) = ch.get("finish_reason").and_then(|x| x.as_str()) {
                    if !fr.is_empty() {
                        out.extend(self.flush_calls());
                        out.push(StreamEvent::Finish {
                            reason: map_finish(fr),
                            raw: Some(fr.to_string()),
                        });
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
        let mut out = self.flush_calls();
        out.push(StreamEvent::Finish { reason: FinishReason::Stop, raw: None });
        self.finished = true;
        out
    }

    fn flush_calls(&mut self) -> Vec<StreamEvent> {
        let mut keys: Vec<u64> = self.pending.keys().copied().collect();
        keys.sort_unstable();
        let mut out = Vec::new();
        for k in keys {
            if let Some(p) = self.pending.remove(&k) {
                let arguments = close_truncated_json(&p.args).unwrap_or_else(|| json!({}));
                out.push(StreamEvent::tool_call_done(p.id, p.name, arguments));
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
    Usage {
        input_tokens: u.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        output_tokens: u.get("completion_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
        cache_read_tokens: u
            .get("prompt_cache_hit_tokens")
            .and_then(|x| x.as_u64())
            .or_else(|| u.pointer("/prompt_tokens_details/cached_tokens").and_then(|x| x.as_u64()))
            .unwrap_or(0),
        cache_creation_tokens: u
            .get("prompt_cache_miss_tokens")
            .and_then(|x| x.as_u64())
            .or_else(|| u.pointer("/prompt_tokens_details/cache_creation_tokens").and_then(|x| x.as_u64()))
            .unwrap_or(0),
    }
}

/// OpenAI-compatible provider (DeepSeek primary; also parses GPT / other compatible models).
pub struct OpenAiCompatProvider {
    base_url: String,
    api_key: String,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .unwrap_or_default();
        Self { base_url, api_key: api_key.into(), client }
    }

    pub fn from_env() -> Self {
        let base_url = std::env::var("TESSERA_BASE_URL").unwrap_or_else(|_| "https://api.deepseek.com".into());
        let api_key = std::env::var("TESSERA_API_KEY")
            .or_else(|_| std::env::var("DEEPSEEK_API_KEY"))
            .unwrap_or_default();
        Self::new(base_url, api_key)
    }
}

#[async_trait]
impl Provider for OpenAiCompatProvider {
    async fn stream(&self, req: ModelRequest, cancel: CancellationToken) -> Result<EventStream, LlmError> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = build_request(&req);
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout(e.to_string())
                } else {
                    LlmError::Transport(e.to_string())
                }
            })?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(classify_http_status(status.as_u16(), &text));
        }
        let (tx, rx) = mpsc::channel::<Result<StreamEvent, LlmError>>(256);
        tokio::spawn(async move {
            let mut stream = resp.bytes_stream();
            let mut reader = SseReader::new();
            let mut state = OpenAiStreamState::new();
            let mut done = false;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(LlmError::Unknown("cancelled".into()))).await;
                        return;
                    }
                    chunk = stream.next() => {
                        match chunk {
                            None => break,
                            Some(Err(e)) => {
                                let _ = tx.send(Err(LlmError::Transport(e.to_string()))).await;
                                return;
                            }
                            Some(Ok(bytes)) => {
                                let s = String::from_utf8_lossy(&bytes).to_string();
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
            if let Some((_n, data)) = reader.flush() {
                for ev in state.feed_chunk(&data) {
                    let _ = tx.send(Ok(ev)).await;
                }
            }
            if !done {
                for ev in state.finish() {
                    let _ = tx.send(Ok(ev)).await;
                }
            }
        });
        Ok(stream_from_receiver(rx))
    }

    fn capabilities(&self, model: &str) -> ModelCaps {
        if model.starts_with("deepseek") {
            crate::caps::deepseek_caps()
        } else {
            crate::caps::generic_openai_caps()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_protocol::{Message, ToolSpec};

    #[test]
    fn request_shape() {
        let req = ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("hi"),
                Message::assistant(vec![Block::ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: json!({"path": "a"}),
                }]),
                Message::user_blocks(vec![Block::ToolResult {
                    call_id: "c1".into(),
                    content: vec![Block::text("ok")],
                    is_error: false,
                }]),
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
    fn stream_text_tool_usage() {
        let mut st = OpenAiStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"content":"Hel"}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"content":"lo"}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read","arguments":"{\"path\":"}}]}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#));
        evs.extend(st.feed_chunk(r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"prompt_cache_hit_tokens":6,"prompt_cache_miss_tokens":4}}"#));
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
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::Usage { usage } if usage.input_tokens == 10 && usage.cache_read_tokens == 6 && usage.cache_creation_tokens == 4)));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::Finish { reason: FinishReason::ToolCalls, .. })));
    }
}
