//! What providers refuse, and how the adapters deal with it. A local server
//! plays the provider.

use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tea_llm::anthropic::{build_request, AnthropicProvider, AnthropicStreamState};
use tea_llm::openai_compat::{self, OpenAiCompatProvider, OpenAiStreamState};
use tea_llm::provider::{LlmError, ModelRequest, Provider};
use tea_llm::Reply;
use tea_protocol::{Block, Message};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn request(model: &str, effort: Option<&str>, messages: Vec<Message>) -> ModelRequest {
    // Tea asks for temperature 0 unless the user has chosen another one.
    ModelRequest { model: model.into(), messages, tools: vec![], max_output_tokens: None, temperature: Some(0.0), reasoning_effort: effort.map(Into::into) }
}

fn thought(text: &str, signature: &str) -> Block {
    Block::Reasoning { text: text.into(), signature: Some(signature.into()) }
}

fn call(id: &str) -> Block {
    Block::ToolCall { id: id.into(), name: "read".into(), arguments: json!({"path": "a.rs"}) }
}

fn result(id: &str) -> Message {
    Message::user_blocks(vec![Block::ToolResult { call_id: id.into(), content: vec![Block::text("fn main() {}")], is_error: false }])
}

/// A provider with a list of answers. Returns its address and the requests it got.
async fn provider(answers: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        for (status, answer) in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let body = loop {
                let mut part = [0u8; 4096];
                let length = socket.read(&mut part).await.unwrap();
                received.extend_from_slice(&part[..length]);
                let text = String::from_utf8_lossy(&received);
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let expected = head.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ").map(|n| n.parse::<usize>().unwrap()));
                if body.len() >= expected.unwrap() {
                    break body.to_string();
                }
            };
            seen.lock().unwrap().push(serde_json::from_str(&body).unwrap());
            let head = format!("HTTP/1.1 {status} x\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", answer.len());
            socket.write_all(format!("{head}{answer}").as_bytes()).await.unwrap();
        }
    });
    (address, requests)
}

async fn ask(provider: &dyn Provider, request: ModelRequest) -> Result<Reply, LlmError> {
    let mut stream = provider.stream(request, CancellationToken::new()).await?;
    let mut reply = Reply::default();
    while let Some(event) = stream.next().await {
        reply.add(event?);
    }
    Ok(reply)
}

/// A reply of Claude with these blocks, as the API streams it.
fn claude_stream(blocks: &[Value]) -> Vec<(&'static str, Value)> {
    let mut events = vec![("message_start", json!({"type": "message_start", "message": {"usage": {"input_tokens": 9}}}))];
    for (index, block) in blocks.iter().enumerate() {
        let (start, deltas) = match block["type"].as_str().unwrap() {
            "thinking" => (
                json!({"type": "thinking", "thinking": ""}),
                vec![json!({"type": "thinking_delta", "thinking": block["thinking"]}), json!({"type": "signature_delta", "signature": block["signature"]})],
            ),
            "text" => (json!({"type": "text", "text": ""}), vec![json!({"type": "text_delta", "text": block["text"]})]),
            "tool_use" => (
                json!({"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}),
                vec![json!({"type": "input_json_delta", "partial_json": block["input"].to_string()})],
            ),
            _ => (block.clone(), vec![]),
        };
        events.push(("content_block_start", json!({"type": "content_block_start", "index": index, "content_block": start})));
        events.extend(deltas.into_iter().map(|delta| ("content_block_delta", json!({"type": "content_block_delta", "index": index, "delta": delta}))));
        events.push(("content_block_stop", json!({"type": "content_block_stop", "index": index})));
    }
    events.push(("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 5}})));
    events.push(("message_stop", json!({"type": "message_stop"})));
    events
}

fn sse(events: Vec<(&'static str, Value)>) -> String {
    events.into_iter().map(|(name, data)| format!("event: {name}\ndata: {data}\n\n")).collect()
}

#[test]
fn claude_gets_its_reply_back_as_it_was() {
    let blocks = [
        json!({"type": "thinking", "thinking": "look at the file first", "signature": "sig-1"}),
        json!({"type": "text", "text": "I will read it."}),
        // Newer models send the signature alone unless they are asked for a summary.
        json!({"type": "thinking", "thinking": "", "signature": "sig-2"}),
        json!({"type": "redacted_thinking", "data": "c2VjcmV0"}),
        json!({"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a.rs"}}),
    ];
    let mut state = AnthropicStreamState::new();
    let mut reply = Reply::default();
    claude_stream(&blocks).iter().flat_map(|(name, data)| state.feed_event(name, &data.to_string())).for_each(|event| reply.add(event));

    // Through the log of the session, as after a restart.
    let saved = serde_json::to_string(&reply.blocks).unwrap();
    let history = vec![Message::user("fix it"), Message::assistant(serde_json::from_str(&saved).unwrap()), result("t1")];
    for model in ["claude-sonnet-5-6", "claude-haiku-4-5"] {
        let body = build_request(&request(model, Some("high"), history.clone()));
        assert_eq!(body["messages"][1]["content"], json!(blocks), "{model}");
        assert!(body["thinking"].is_object(), "{model}");
    }
}

/// The user presses Stop while the model is thinking, and writes again.
#[test]
fn nothing_empty_is_sent_after_a_reply_was_stopped() {
    let stopped = Message::assistant(vec![Block::Reasoning { text: "let me think".into(), signature: None }]);
    let history = vec![Message::user("first"), stopped, Message::user("second")];
    let texts = |body: &Value| body["messages"].as_array().unwrap().iter().map(|message| message["content"].clone()).collect::<Vec<_>>();
    for (model, effort) in [("claude-sonnet-5-6", None), ("claude-haiku-4-5", None), ("claude-haiku-4-5", Some("high"))] {
        let sent = texts(&build_request(&request(model, effort, history.clone())));
        assert_eq!(sent, [json!([{"type": "text", "text": "first"}]), json!([{"type": "text", "text": "second"}])], "{model}, {effort:?}");
    }
    let sent = texts(&openai_compat::build_request(&request("deepseek-flash", None, history)));
    assert_eq!(sent, [json!("first"), json!("second")]);

    // A blank answer before a tool call does no harm either.
    let history = vec![Message::user("go"), Message::assistant(vec![Block::text("\n"), call("t1")]), result("t1")];
    let body = build_request(&request("claude-sonnet-5-6", None, history));
    assert_eq!(body["messages"][1]["content"], json!([{"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a.rs"}}]));
}

/// Older models want a turn with tool calls to start with its thinking, which
/// folding a long conversation may have removed.
#[test]
fn an_older_claude_is_not_asked_to_think_in_a_turn_that_lost_its_thinking() {
    let with_thinking = [Message::assistant(vec![thought("hm", "sig-1"), call("t1")]), result("t1")];
    let without = [Message::assistant(vec![call("t2")]), result("t2")];
    let history = |turn: &[&[Message]]| {
        [&[Message::user("earlier"), Message::assistant(vec![Block::text("done")]), Message::user("fix it")], turn.concat().as_slice()].concat()
    };
    for (turn, thinks) in [
        (vec![], true),
        (vec![&with_thinking[..]], true),
        (vec![&with_thinking[..], &without[..]], true),
        (vec![&without[..]], false),
        (vec![&without[..], &with_thinking[..]], false),
    ] {
        let body = build_request(&request("claude-haiku-4-5", Some("high"), history(&turn)));
        assert_eq!(body["thinking"]["type"] == "enabled", thinks, "{}", body["messages"]);
        // What decides for itself when to think does not mind.
        assert_eq!(build_request(&request("claude-sonnet-4-6", Some("high"), history(&turn)))["thinking"]["type"], "adaptive");
    }
}

/// The newest models check that nothing before their thinking has changed.
#[tokio::test]
async fn thinking_from_before_a_change_is_left_out_once_it_was_refused() {
    let refusal = json!({"type": "error", "error": {"type": "invalid_request_error", "message":
        "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}});
    let answer =
        |signature: &str| sse(claude_stream(&[json!({"type": "thinking", "thinking": "new", "signature": signature}), json!({"type": "text", "text": "ok"})]));
    let (address, requests) = provider(vec![(400, refusal.to_string()), (200, answer("sig-new")), (200, answer("sig-newer"))]).await;
    let claude = AnthropicProvider::new(address, "key");

    let mut history = vec![
        Message::user("[compacted] what happened so far"),
        Message::assistant(vec![thought("old", "sig-old"), Block::RedactedReasoning { data: "old-secret".into() }, call("t1")]),
        result("t1"),
    ];
    let reply = ask(&claude, request("claude-sonnet-5-6", None, history.clone())).await.unwrap();
    assert_eq!(reply.text(), "ok");
    history.extend([Message::assistant(reply.blocks), Message::user("go on")]);
    ask(&claude, request("claude-sonnet-5-6", None, history)).await.unwrap();

    let signatures: Vec<Vec<String>> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|body| {
            let blocks = body["messages"].as_array().unwrap().iter().flat_map(|message| message["content"].as_array().unwrap());
            blocks.filter_map(|block| block["signature"].as_str().or(block["data"].as_str())).map(Into::into).collect()
        })
        .collect();
    assert_eq!(signatures, [vec!["sig-old", "old-secret"], vec![], vec!["sig-new"]]);
}

/// Other refusals are reported, and not tried again.
#[tokio::test]
async fn a_request_is_repeated_only_when_something_was_left_out() {
    let (address, requests) = provider(vec![(400, "messages.1: thinking: signature required".into())]).await;
    let history = vec![Message::user("hi"), Message::assistant(vec![Block::text("hello")]), Message::user("go on")];
    let error = ask(&AnthropicProvider::new(address, "key"), request("claude-sonnet-5-6", None, history)).await.unwrap_err();
    assert!(matches!(error, LlmError::BadRequest(_)), "{error}");
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn models_that_choose_their_temperature_still_answer() {
    let temperature = r#"{"error":{"message":"Unsupported value: 'temperature' does not support 0 with this model. Only the default (1) value is supported.","type":"invalid_request_error","param":"temperature"}}"#;
    let limit = r#"{"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."}}"#;
    let answer = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (address, requests) = provider(vec![(400, limit.into()), (400, temperature.into()), (200, answer.into()), (200, answer.into())]).await;
    let openai = OpenAiCompatProvider::new(address, "key");
    for _ in 0..2 {
        let mut request = request("gpt-6.3-astra", None, vec![Message::user("hi")]);
        request.max_output_tokens = Some(2048);
        assert_eq!(ask(&openai, request).await.unwrap().text(), "hi");
    }
    let sent: Vec<_> =
        requests.lock().unwrap().iter().map(|body| ["temperature", "max_tokens", "max_completion_tokens"].map(|name| body.get(name).is_some())).collect();
    assert_eq!(sent, [[true, true, false], [true, false, true], [false, false, true], [false, false, true]]);
}

/// From the documentation and the error reports of the providers.
#[test]
fn a_conversation_that_is_too_long_is_recognized() {
    let too_long = |status, text: &str| matches!(tea_llm::provider::classify_http_status(status, text), LlmError::ContextOverflow(_));
    for text in [
        "prompt is too long: 213462 tokens > 200000 maximum",
        "input length and `max_tokens` exceed context limit: 188240 + 21333 > 200000",
        "Input is too long for requested model.",
        "This model's maximum context length is 131072 tokens. However, you requested 140000 tokens",
        "Your input exceeds the context window of this model. Please adjust your input and try again.",
        "The input token count (1196265) exceeds the maximum number of tokens allowed (1048575).",
        "This model's maximum prompt length is 131072 but the request contains 537812 tokens.",
        "Invalid request: Your request exceeded model token limit: 262144 (requested: 270000)",
        "Input token length too long",
        r#"{"error":{"code":"1261","message":"Prompt exceeds max length"}}"#,
        "Range of input length should be [1, 129024]",
        "Please reduce the length of the messages or completion.",
        "invalid params, context window exceeds limit (2013)",
        "the request exceeds the available context size, try increasing it",
    ] {
        assert!(too_long(400, text), "{text}");
    }
    assert!(too_long(413, "Request Entity Too Large"));
    for text in ["max_tokens is too large: 99999. This model supports at most 16384 completion tokens", "temperature: range is 0..1", "model not found"] {
        assert!(!too_long(400, text), "{text}");
    }
    assert!(!too_long(429, "Request too large for model: tokens per minute"));
}

/// The pieces of two calls at the same time, from providers with habits of their own.
#[test]
fn parallel_calls_stay_apart() {
    let calls = |pieces: &[Value]| {
        let mut state = OpenAiStreamState::new();
        let mut reply = Reply::default();
        let mut feed = |data: Value| state.feed_chunk(&data.to_string()).into_iter().for_each(|event| reply.add(event));
        pieces.iter().for_each(|piece| feed(json!({"choices": [{"delta": {"tool_calls": [piece]}}]})));
        feed(json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}));
        reply.calls().into_iter().map(|call| (call.id, call.arguments["path"].as_str().unwrap_or("broken").to_string())).collect::<Vec<_>>()
    };
    let whole = |index: Value, id: &str, path: &str| {
        let mut piece = json!({"id": id, "function": {"name": "read", "arguments": json!({"path": path}).to_string()}});
        if !index.is_null() {
            piece["index"] = index;
        }
        piece
    };
    let pair = |one: &str, other: &str| vec![(one.to_string(), "a.rs".to_string()), (other.to_string(), "b.rs".to_string())];
    // By the book, without an index, and with the same index for every call.
    assert_eq!(calls(&[whole(json!(0), "c1", "a.rs"), whole(json!(1), "c2", "b.rs")]), pair("c1", "c2"));
    assert_eq!(calls(&[whole(Value::Null, "c1", "a.rs"), whole(Value::Null, "c2", "b.rs")]), pair("c1", "c2"));
    assert_eq!(calls(&[whole(json!(0), "c1", "a.rs"), whole(json!(0), "c2", "b.rs")]), pair("c1", "c2"));
    // Nothing tells them apart but the name.
    assert_eq!(calls(&[whole(Value::Null, "", "a.rs"), whole(Value::Null, "", "b.rs")]), pair("call_0", "call_1"));
    // In pieces: the later ones have no id, or a new one each.
    for (later, index) in [("", Value::Null), ("", json!(0)), ("another", json!(0))] {
        let begin = |id: &str, index: &Value| json!({"index": index, "id": id, "function": {"name": "read", "arguments": "{\"path\":"}});
        let end = |path: &str, index: &Value| json!({"index": index, "id": later, "function": {"arguments": format!("\"{path}\"}}")}});
        let second = if index.is_null() { Value::Null } else { json!(1) };
        let paths: Vec<String> =
            calls(&[begin("c1", &index), end("a.rs", &index), begin("c2", &second), end("b.rs", &second)]).into_iter().map(|call| call.1).collect();
        assert_eq!(paths, ["a.rs", "b.rs"], "id {later:?}, index {index}");
    }
}

/// Nothing in it that the API refuses. All generations are tested in `claude.rs`.
#[test]
fn the_default_model_gets_a_request_that_it_takes() {
    let hi = || vec![Message::user("hi")];
    let messages = json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}]);
    let mut expected = json!({
        "model": "claude-sonnet-5-6", "max_tokens": 64_000, "stream": true, "messages": messages,
        "thinking": {"type": "adaptive", "display": "summarized"},
    });
    assert_eq!(build_request(&request("claude-sonnet-5-6", None, hi())), expected);
    expected["output_config"] = json!({"effort": "high"});
    assert_eq!(build_request(&request("claude-sonnet-5-6", Some("high"), hi())), expected);
}
