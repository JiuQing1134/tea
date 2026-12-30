use crate::sse::parse_sse;
use crate::types::{ResponseSummary, TokenUsage, ToolCall};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Classify a request by its API shape.
///
/// Path suffixes win; otherwise an Anthropic version header plus either a
/// `thinking` field or a `system` array identifies a Messages request.
pub fn detect_provider_kind(path: &str, headers: &[(String, String)], request_json: Option<&Value>) -> String {
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    let trimmed = path_only.trim_end_matches('/');
    if trimmed.ends_with("/messages") {
        return "anthropic".to_string();
    }
    if trimmed.ends_with("/responses") {
        return "openai-responses".to_string();
    }
    if trimmed.ends_with("/chat/completions") {
        return "openai-chat".to_string();
    }
    let has_anthropic_version = headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("anthropic-version") && !value.trim().is_empty());
    let anthropic_body =
        request_json.and_then(Value::as_object).is_some_and(|body| body.contains_key("thinking") || body.get("system").is_some_and(Value::is_array));
    if has_anthropic_version && anthropic_body {
        return "anthropic".to_string();
    }
    "other".to_string()
}

/// True when a response body looks like Server-Sent Events, from either the
/// `Content-Type` header or the body itself.
pub fn is_event_stream(content_type: Option<&str>, body: &str) -> bool {
    if content_type.is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream")) {
        return true;
    }
    body.trim_start_matches('\u{feff}').lines().take(16).any(|line| {
        let line = line.trim_start();
        line.starts_with("data:") || line.starts_with("event:")
    })
}

/// Summarize a response body according to its provider kind.
///
/// SSE bodies are parsed event by event; everything else is parsed as JSON.
/// Unknown providers, malformed JSON, and opaque bodies return an empty
/// summary.
pub fn summarize(provider_kind: &str, content_type: Option<&str>, body: &str) -> ResponseSummary {
    if body.is_empty() {
        return ResponseSummary::default();
    }
    let sse = is_event_stream(content_type, body);
    match provider_kind {
        "anthropic" => {
            if sse {
                summarize_anthropic_sse(body)
            } else {
                summarize_anthropic_json(body)
            }
        }
        "openai-responses" => {
            if sse {
                summarize_responses_sse(body)
            } else {
                summarize_responses_json(body)
            }
        }
        "openai-chat" => {
            if sse {
                summarize_chat_sse(body)
            } else {
                summarize_chat_json(body)
            }
        }
        _ => ResponseSummary::default(),
    }
}

fn text_field(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn parse_tool_arguments(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(raw.to_string()))
}

fn append_reasoning(summary: &mut ResponseSummary, text: &str) {
    summary.reasoning.get_or_insert_with(String::new).push_str(text);
}

fn append_signature(summary: &mut ResponseSummary, signature: &str) {
    summary.reasoning_signature.get_or_insert_with(String::new).push_str(signature);
}

// ---------------------------------------------------------------------------
// Anthropic Messages
// ---------------------------------------------------------------------------

fn apply_anthropic_usage(slot: &mut Option<TokenUsage>, usage: &Value) {
    if !usage.is_object() {
        return;
    }
    let entry = slot.get_or_insert_with(TokenUsage::default);
    if let Some(value) = usage.get("input_tokens").and_then(Value::as_u64) {
        entry.input_tokens = value;
    }
    if let Some(value) = usage.get("output_tokens").and_then(Value::as_u64) {
        entry.output_tokens = value;
    }
    if let Some(value) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
        entry.cache_read_tokens = value;
    }
    if let Some(value) = usage.get("cache_creation_input_tokens").and_then(Value::as_u64) {
        entry.cache_write_tokens = value;
    }
}

struct PendingAnthropicTool {
    index: u64,
    id: String,
    name: String,
    initial_input: Option<Value>,
    raw_arguments: String,
}

fn finalize_anthropic_tool(tool: PendingAnthropicTool) -> ToolCall {
    let arguments = if tool.raw_arguments.trim().is_empty() {
        tool.initial_input.filter(|value| !(value.is_object() && value.as_object().is_some_and(|map| map.is_empty()))).unwrap_or_else(|| json!({}))
    } else {
        parse_tool_arguments(&tool.raw_arguments)
    };
    ToolCall { id: tool.id, name: tool.name, arguments }
}

fn summarize_anthropic_sse(body: &str) -> ResponseSummary {
    let mut summary = ResponseSummary::default();
    let mut tools: Vec<PendingAnthropicTool> = Vec::new();

    for event in parse_sse(body) {
        let Ok(value) = serde_json::from_str::<Value>(event.data.trim()) else {
            continue;
        };
        let kind = value.get("type").and_then(Value::as_str).or(event.event.as_deref()).unwrap_or("");
        match kind {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    apply_anthropic_usage(&mut summary.usage, usage);
                }
            }
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(block) = value.get("content_block") else {
                    continue;
                };
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            summary.text.push_str(text);
                        }
                    }
                    Some("thinking") => {
                        if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                            append_reasoning(&mut summary, thinking);
                        }
                        if let Some(signature) = block.get("signature").and_then(Value::as_str) {
                            append_signature(&mut summary, signature);
                        }
                    }
                    Some("tool_use") => tools.push(PendingAnthropicTool {
                        index,
                        id: text_field(block, "id"),
                        name: text_field(block, "name"),
                        initial_input: block.get("input").cloned(),
                        raw_arguments: String::new(),
                    }),
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(delta) = value.get("delta") else {
                    continue;
                };
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            summary.text.push_str(text);
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                            append_reasoning(&mut summary, thinking);
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(signature) = delta.get("signature").and_then(Value::as_str) {
                            append_signature(&mut summary, signature);
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            if let Some(tool) = tools.iter_mut().find(|tool| tool.index == index) {
                                tool.raw_arguments.push_str(partial);
                            }
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    summary.finish_reason = Some(reason.to_string());
                }
                if let Some(usage) = value.get("usage") {
                    apply_anthropic_usage(&mut summary.usage, usage);
                }
            }
            _ => {}
        }
    }

    summary.tool_calls = tools.into_iter().map(finalize_anthropic_tool).collect();
    summary
}

fn summarize_anthropic_json(body: &str) -> ResponseSummary {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return ResponseSummary::default();
    };
    let mut summary = ResponseSummary::default();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        summary.text.push_str(text);
                    }
                }
                Some("thinking") => {
                    if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                        append_reasoning(&mut summary, thinking);
                    }
                    if let Some(signature) = block.get("signature").and_then(Value::as_str) {
                        append_signature(&mut summary, signature);
                    }
                }
                Some("tool_use") => {
                    let arguments = block.get("input").filter(|input| !input.is_null()).cloned().unwrap_or_else(|| json!({}));
                    summary.tool_calls.push(ToolCall { id: text_field(block, "id"), name: text_field(block, "name"), arguments });
                }
                _ => {}
            }
        }
    }
    summary.finish_reason = value.get("stop_reason").and_then(Value::as_str).map(str::to_string);
    if let Some(usage) = value.get("usage") {
        apply_anthropic_usage(&mut summary.usage, usage);
    }
    summary
}

// ---------------------------------------------------------------------------
// OpenAI Responses
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct PendingCall {
    item_id: Option<String>,
    output_index: Option<u64>,
    item_type: Option<String>,
    call_id: String,
    name: String,
    item_arguments: String,
    done_arguments: Option<String>,
    delta_arguments: String,
}

fn ensure_pending(pending: &mut Vec<PendingCall>, item_id: Option<String>, output_index: Option<u64>) -> &mut PendingCall {
    let position = item_id.as_deref().and_then(|id| pending.iter().position(|entry| entry.item_id.as_deref() == Some(id))).or_else(|| {
        output_index.and_then(|index| pending.iter().position(|entry| entry.output_index == Some(index) && (entry.item_id.is_none() || item_id.is_none())))
    });
    let index = match position {
        Some(index) => {
            let entry = &mut pending[index];
            if entry.item_id.is_none() {
                entry.item_id = item_id;
            }
            if entry.output_index.is_none() {
                entry.output_index = output_index;
            }
            index
        }
        None => {
            pending.push(PendingCall { item_id, output_index, ..PendingCall::default() });
            pending.len() - 1
        }
    };
    &mut pending[index]
}

fn update_pending_from_item(pending: &mut Vec<PendingCall>, event: &Value, item: &Value, done: bool) {
    let item_id = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| event.get("item_id").and_then(Value::as_str).map(str::to_string));
    let output_index = event.get("output_index").and_then(Value::as_u64);
    let entry = ensure_pending(pending, item_id, output_index);
    if let Some(kind) = item.get("type").and_then(Value::as_str) {
        entry.item_type = Some(kind.to_string());
    }
    if let Some(call_id) = item.get("call_id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
        entry.call_id = call_id.to_string();
    }
    if let Some(name) = item.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()) {
        entry.name = name.to_string();
    }
    if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
        entry.item_arguments = arguments.to_string();
        if done && !arguments.is_empty() {
            entry.done_arguments = Some(arguments.to_string());
        }
    }
}

fn pending_arguments(entry: Option<&PendingCall>) -> String {
    let Some(entry) = entry else {
        return String::new();
    };
    if let Some(done) = entry.done_arguments.as_ref().filter(|arguments| !arguments.trim().is_empty()) {
        return done.clone();
    }
    if !entry.delta_arguments.is_empty() {
        return entry.delta_arguments.clone();
    }
    entry.item_arguments.clone()
}

fn append_text_parts(out: &mut String, content: Option<&Value>) {
    match content {
        Some(Value::String(text)) => out.push_str(text),
        Some(Value::Array(parts)) => {
            for part in parts {
                if let Some(text) = part.as_str() {
                    out.push_str(text);
                } else if let Some(text) = part.get("text").and_then(Value::as_str).or_else(|| part.get("refusal").and_then(Value::as_str)) {
                    out.push_str(text);
                }
            }
        }
        _ => {}
    }
}

fn extract_responses_text(items: &[Value], delta_text: &str) -> String {
    let mut text = String::new();
    let mut saw_message = false;
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        saw_message = true;
        append_text_parts(&mut text, item.get("content"));
    }
    if !saw_message || text.is_empty() {
        return delta_text.to_string();
    }
    text
}

fn extract_responses_reasoning(items: &[Value]) -> String {
    let mut out = String::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("reasoning") {
            continue;
        }
        let mut piece = String::new();
        append_text_parts(&mut piece, item.get("content"));
        if piece.is_empty() {
            append_text_parts(&mut piece, item.get("summary"));
        }
        out.push_str(&piece);
    }
    out
}

fn responses_tool_calls_from_items(items: &[Value], pending: &[PendingCall]) -> Vec<ToolCall> {
    let mut calls = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let item_id = item.get("id").and_then(Value::as_str).filter(|id| !id.is_empty());
        let call_id = item.get("call_id").and_then(Value::as_str).filter(|id| !id.is_empty());
        let entry = item_id
            .and_then(|id| pending.iter().find(|entry| entry.item_id.as_deref() == Some(id)))
            .or_else(|| call_id.and_then(|id| pending.iter().find(|entry| entry.call_id == id)));
        let raw_item = item.get("arguments");
        let raw = match raw_item {
            Some(Value::String(arguments)) if !arguments.trim().is_empty() => arguments.clone(),
            _ => pending_arguments(entry),
        };
        let arguments = match raw_item {
            Some(Value::String(_)) | None => parse_tool_arguments(&raw),
            Some(other) => other.clone(),
        };
        let id = item_id
            .or(call_id)
            .or_else(|| entry.and_then(|entry| entry.item_id.as_deref().filter(|id| !id.is_empty())))
            .or_else(|| entry.map(|entry| entry.call_id.as_str()).filter(|id| !id.is_empty()))
            .unwrap_or("")
            .to_string();
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .or_else(|| entry.map(|entry| entry.name.as_str()).filter(|name| !name.is_empty()))
            .unwrap_or("")
            .to_string();
        calls.push(ToolCall { id, name, arguments });
    }
    calls
}

fn responses_tool_calls_from_pending(pending: &[PendingCall]) -> Vec<ToolCall> {
    pending
        .iter()
        .filter(|entry| entry.item_type.as_deref() == Some("function_call"))
        .map(|entry| {
            let raw = pending_arguments(Some(entry));
            let id = entry
                .item_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .or_else(|| (!entry.call_id.is_empty()).then_some(entry.call_id.as_str()))
                .unwrap_or("")
                .to_string();
            ToolCall { id, name: entry.name.clone(), arguments: parse_tool_arguments(&raw) }
        })
        .collect()
}

fn parse_responses_usage(usage: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: usage.pointer("/input_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_write_tokens: 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_responses_summary(
    final_response: Option<&Value>,
    items: &[Value],
    delta_text: &str,
    delta_reasoning_content: &str,
    delta_reasoning_summary: &str,
    pending: &[PendingCall],
    status_hint: Option<&str>,
) -> ResponseSummary {
    let mut summary = ResponseSummary { text: extract_responses_text(items, delta_text), ..ResponseSummary::default() };

    let reasoning = extract_responses_reasoning(items);
    summary.reasoning = if !reasoning.is_empty() {
        Some(reasoning)
    } else if !delta_reasoning_content.is_empty() {
        Some(delta_reasoning_content.to_string())
    } else if !delta_reasoning_summary.is_empty() {
        Some(delta_reasoning_summary.to_string())
    } else {
        None
    };

    let mut calls = responses_tool_calls_from_items(items, pending);
    if calls.is_empty() {
        calls = responses_tool_calls_from_pending(pending);
    }
    summary.tool_calls = calls;

    match final_response {
        Some(response) => {
            summary.usage = response.get("usage").filter(|usage| usage.is_object()).map(parse_responses_usage);
            let reason = response.pointer("/incomplete_details/reason").and_then(Value::as_str).filter(|reason| !reason.is_empty());
            let status = response.get("status").and_then(Value::as_str).filter(|status| !status.is_empty());
            summary.finish_reason = reason.or(status).or(status_hint).map(str::to_string);
        }
        None => summary.finish_reason = status_hint.map(str::to_string),
    }
    summary
}

fn summarize_responses_sse(body: &str) -> ResponseSummary {
    let mut delta_text = String::new();
    let mut delta_reasoning_content = String::new();
    let mut delta_reasoning_summary = String::new();
    let mut done_items: Vec<Value> = Vec::new();
    let mut pending: Vec<PendingCall> = Vec::new();
    let mut final_response: Option<Value> = None;
    let mut status_hint: Option<&'static str> = None;

    for event in parse_sse(body) {
        let Ok(value) = serde_json::from_str::<Value>(event.data.trim()) else {
            continue;
        };
        let kind = value.get("type").and_then(Value::as_str).or(event.event.as_deref()).unwrap_or("");
        match kind {
            "response.output_item.added" => {
                if let Some(item) = value.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        update_pending_from_item(&mut pending, &value, item, false);
                    }
                }
            }
            "response.output_item.done" => {
                if let Some(item) = value.get("item") {
                    done_items.push(item.clone());
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        update_pending_from_item(&mut pending, &value, item, true);
                    }
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    delta_text.push_str(delta);
                }
            }
            "response.reasoning_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    delta_reasoning_content.push_str(delta);
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    delta_reasoning_summary.push_str(delta);
                }
            }
            "response.function_call_arguments.delta" => {
                let item_id = value.get("item_id").and_then(Value::as_str).map(str::to_string);
                let output_index = value.get("output_index").and_then(Value::as_u64);
                let entry = ensure_pending(&mut pending, item_id, output_index);
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    entry.delta_arguments.push_str(delta);
                }
            }
            "response.function_call_arguments.done" => {
                let item_id = value.get("item_id").and_then(Value::as_str).map(str::to_string);
                let output_index = value.get("output_index").and_then(Value::as_u64);
                let entry = ensure_pending(&mut pending, item_id, output_index);
                if let Some(arguments) = value.get("arguments").and_then(Value::as_str) {
                    entry.done_arguments = Some(arguments.to_string());
                }
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                if let Some(response) = value.get("response") {
                    final_response = Some(response.clone());
                }
                status_hint = Some(match kind {
                    "response.completed" => "completed",
                    "response.incomplete" => "incomplete",
                    _ => "failed",
                });
            }
            _ => {}
        }
    }

    let final_output = final_response.as_ref().and_then(|response| response.get("output")).and_then(Value::as_array);
    let items: &[Value] = match final_output {
        Some(items) => items.as_slice(),
        None => done_items.as_slice(),
    };
    build_responses_summary(final_response.as_ref(), items, &delta_text, &delta_reasoning_content, &delta_reasoning_summary, &pending, status_hint)
}

fn summarize_responses_json(body: &str) -> ResponseSummary {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return ResponseSummary::default();
    };
    let items: &[Value] = value.get("output").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    build_responses_summary(Some(&value), items, "", "", "", &[], None)
}

// ---------------------------------------------------------------------------
// OpenAI Chat Completions
// ---------------------------------------------------------------------------

fn parse_chat_usage(usage: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
        output_tokens: usage.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read_tokens: usage.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_write_tokens: 0,
    }
}

fn append_chat_content(out: &mut String, content: &Value) {
    match content {
        Value::String(text) => out.push_str(text),
        Value::Array(parts) => {
            for part in parts {
                if let Some(text) = part.as_str() {
                    out.push_str(text);
                } else if let Some(text) = part.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
        }
        _ => {}
    }
}

fn chat_reasoning_text(message: &Value) -> Option<&str> {
    message.get("reasoning_content").and_then(Value::as_str).or_else(|| message.get("reasoning").and_then(Value::as_str)).filter(|text| !text.is_empty())
}

#[derive(Default)]
struct PendingChatTool {
    id: String,
    name: String,
    arguments: String,
}

fn summarize_chat_sse(body: &str) -> ResponseSummary {
    let mut summary = ResponseSummary::default();
    let mut tools: BTreeMap<u64, PendingChatTool> = BTreeMap::new();

    for event in parse_sse(body) {
        let Ok(value) = serde_json::from_str::<Value>(event.data.trim()) else {
            continue;
        };
        if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
            summary.usage = Some(parse_chat_usage(usage));
        }
        let Some(choice) = value.pointer("/choices/0") else {
            continue;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(content) = delta.get("content") {
                append_chat_content(&mut summary.text, content);
            }
            if let Some(reasoning) = chat_reasoning_text(delta) {
                append_reasoning(&mut summary, reasoning);
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for (position, call) in calls.iter().enumerate() {
                    let index = call.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
                    let entry = tools.entry(index).or_default();
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        entry.id.push_str(id);
                    }
                    if let Some(function) = call.get("function") {
                        if let Some(name) = function.get("name").and_then(Value::as_str) {
                            entry.name.push_str(name);
                        }
                        if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                            entry.arguments.push_str(arguments);
                        }
                    }
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            summary.finish_reason = Some(reason.to_string());
        }
    }

    summary.tool_calls = tools.into_values().map(|tool| ToolCall { id: tool.id, name: tool.name, arguments: parse_tool_arguments(&tool.arguments) }).collect();
    summary
}

fn summarize_chat_json(body: &str) -> ResponseSummary {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return ResponseSummary::default();
    };
    let mut summary = ResponseSummary::default();
    if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
        summary.usage = Some(parse_chat_usage(usage));
    }
    let Some(choice) = value.pointer("/choices/0") else {
        return summary;
    };
    if let Some(message) = choice.get("message") {
        if let Some(content) = message.get("content") {
            append_chat_content(&mut summary.text, content);
        }
        if let Some(reasoning) = chat_reasoning_text(message) {
            append_reasoning(&mut summary, reasoning);
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let raw = call.pointer("/function/arguments");
                let arguments = match raw {
                    Some(Value::String(arguments)) => parse_tool_arguments(arguments),
                    Some(other) => other.clone(),
                    None => json!({}),
                };
                summary.tool_calls.push(ToolCall {
                    id: text_field(call, "id"),
                    name: call.pointer("/function/name").and_then(Value::as_str).unwrap_or("").to_string(),
                    arguments,
                });
            }
        }
    }
    summary.finish_reason = choice.get("finish_reason").and_then(Value::as_str).map(str::to_string);
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_provider_kind_from_paths_and_headers() {
        let empty: Vec<(String, String)> = Vec::new();
        assert_eq!(detect_provider_kind("/a/x/v1/messages?beta=true", &empty, None), "anthropic");
        assert_eq!(detect_provider_kind("/a/x/v1/responses", &empty, None), "openai-responses");
        assert_eq!(detect_provider_kind("/a/x/v1/chat/completions", &empty, None), "openai-chat");
        assert_eq!(detect_provider_kind("/a/x/v1/embeddings", &empty, None), "other");

        let headers = vec![("Anthropic-Version".to_string(), "2023-06-01".to_string())];
        let body = json!({"thinking": {"type": "adaptive"}, "messages": []});
        assert_eq!(detect_provider_kind("/a/x/custom", &headers, Some(&body)), "anthropic");
        assert_eq!(detect_provider_kind("/a/x/custom", &empty, Some(&body)), "other");
    }

    #[test]
    fn parses_anthropic_json_response() {
        let body = r#"{"content":[{"type":"thinking","thinking":"plan","signature":"sig"},{"type":"text","text":"done"},{"type":"tool_use","id":"tu_1","name":"read","input":{"path":"a"}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":7,"cache_creation_input_tokens":2}}"#;
        let summary = summarize("anthropic", Some("application/json"), body);
        assert_eq!(summary.text, "done");
        assert_eq!(summary.reasoning.as_deref(), Some("plan"));
        assert_eq!(summary.reasoning_signature.as_deref(), Some("sig"));
        assert_eq!(summary.tool_calls[0].arguments, json!({"path":"a"}));
        assert_eq!(summary.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(summary.usage, Some(TokenUsage { input_tokens: 10, output_tokens: 4, cache_read_tokens: 7, cache_write_tokens: 2 }));
    }

    #[test]
    fn malformed_tool_arguments_fall_back_to_raw_string() {
        let body = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"write\",\"input\":{}}}\n\n\
                    data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n";
        let summary = summarize("anthropic", Some("text/event-stream"), body);
        assert_eq!(summary.tool_calls.len(), 1);
        assert_eq!(summary.tool_calls[0].arguments, Value::String("{\"path\":".to_string()));
    }

    #[test]
    fn responses_json_extracts_items_and_usage() {
        let body = r#"{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"reasoning","summary":[{"type":"summary_text","text":"why"}]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]},{"type":"function_call","id":"fc_1","call_id":"call_1","name":"shell","arguments":"{\"cmd\":\"ls\"}"}],"usage":{"input_tokens":20,"output_tokens":5,"input_tokens_details":{"cached_tokens":12}}}"#;
        let summary = summarize("openai-responses", Some("application/json"), body);
        assert_eq!(summary.text, "hello");
        assert_eq!(summary.reasoning.as_deref(), Some("why"));
        assert_eq!(summary.finish_reason.as_deref(), Some("max_output_tokens"));
        assert_eq!(summary.tool_calls.len(), 1);
        assert_eq!(summary.tool_calls[0].id, "fc_1");
        assert_eq!(summary.tool_calls[0].name, "shell");
        assert_eq!(summary.tool_calls[0].arguments, json!({"cmd":"ls"}));
        assert_eq!(summary.usage, Some(TokenUsage { input_tokens: 20, output_tokens: 5, cache_read_tokens: 12, cache_write_tokens: 0 }));
    }

    #[test]
    fn chat_stream_accumulates_text_reasoning_tools_and_usage() {
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"think \"}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                    data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3,\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n\n\
                    data: [DONE]\n\n";
        let summary = summarize("openai-chat", Some("text/event-stream"), body);
        assert_eq!(summary.text, "Hi");
        assert_eq!(summary.reasoning.as_deref(), Some("think "));
        assert_eq!(summary.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(summary.tool_calls.len(), 1);
        assert_eq!(summary.tool_calls[0].id, "call_1");
        assert_eq!(summary.tool_calls[0].arguments, json!({"path":"a.txt"}));
        assert_eq!(summary.usage, Some(TokenUsage { input_tokens: 9, output_tokens: 3, cache_read_tokens: 4, cache_write_tokens: 0 }));
    }

    #[test]
    fn opaque_body_leaves_default_summary() {
        let summary = summarize("other", Some("text/plain"), "hello world");
        assert_eq!(summary, ResponseSummary::default());
    }
}
