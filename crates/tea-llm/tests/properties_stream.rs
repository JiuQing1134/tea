//! Property tests for streaming decode/parse state machines and provider
//! stream end/cancel semantics (BUG-003, BUG-038, BUG-039, BUG-041, BUG-044,
//! BUG-053). Uses only public APIs, localhost TCP (no external network) and
//! never touches a real mouse/keyboard.

use futures_util::StreamExt;
use proptest::prelude::*;
use serde_json::{json, Value};
use std::time::Duration;
use tea_llm::anthropic::{AnthropicProvider, AnthropicStreamState};
use tea_llm::openai_compat::{OpenAiCompatProvider, OpenAiStreamState};
use tea_llm::provider::{LlmError, ModelRequest, Provider, StreamEvent};
use tea_llm::sse::{strict_tool_arguments, SseReader, INVALID_TOOL_ARGUMENTS_KEY};
use tea_llm::utf8::Utf8Stream;
use tea_llm::{cancelled_error, is_cancelled_error};
use tea_protocol::{Block, FinishReason, Message, Usage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn net_cfg() -> ProptestConfig {
    ProptestConfig { cases: 10, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn base_req(model: &str) -> ModelRequest {
    ModelRequest { model: model.into(), messages: vec![Message::user("hi")], tools: vec![], max_output_tokens: None, temperature: None, reasoning_effort: None }
}

// ---------------------------------------------------------------------------
// BUG-003: incremental UTF-8 / SSE decoding must be invariant to chunk splits
// ---------------------------------------------------------------------------

fn unicode_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof!["[ -~]{0,8}", prop::sample::select(vec!["é", "ü", "中", "文", "日", "😀", "🚀", "𝄞", "👨‍👩‍👧‍👦", "e\u{301}"]).prop_map(String::from),],
        0..20,
    )
    .prop_map(|parts| parts.concat())
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-003: for arbitrary valid UTF-8 text and arbitrary chunk-size
    /// sequences (including 1-byte chunks), `Utf8Stream` reproduces the exact
    /// text, emits no replacement character, and only ever emits a prefix.
    #[test]
    fn prop_bug_003_utf8_stream_any_chunk_split_preserves_text(
        text in unicode_text(),
        sizes in prop::collection::vec(1usize..=7, 0..=8),
    ) {
        let bytes = text.as_bytes();
        let mut stream = Utf8Stream::new();
        let mut out = String::new();
        let mut pos = 0usize;
        let mut si = 0usize;
        while pos < bytes.len() {
            let sz = if sizes.is_empty() { 1 } else { sizes[si % sizes.len()] };
            let end = (pos + sz).min(bytes.len());
            let piece = stream.push(&bytes[pos..end]);
            prop_assert!(!piece.contains('\u{FFFD}'), "valid text produced replacement char");
            prop_assert!(text.starts_with(out.as_str()), "emitted text is not a prefix of the input");
            out.push_str(&piece);
            pos = end;
            si += 1;
        }
        out.push_str(&stream.finish());
        prop_assert_eq!(&out, &text);
    }

    /// BUG-003: for arbitrary byte strings (including invalid UTF-8) and
    /// arbitrary split points, chunked decoding equals `String::from_utf8_lossy`
    /// of the whole buffer.
    #[test]
    fn prop_bug_003_utf8_stream_invalid_bytes_match_lossy(
        bytes in prop::collection::vec(any::<u8>(), 0..28),
        sizes in prop::collection::vec(1usize..=5, 1..=8),
    ) {
        let mut stream = Utf8Stream::new();
        let mut out = String::new();
        let mut pos = 0usize;
        let mut si = 0usize;
        while pos < bytes.len() {
            let sz = sizes[si % sizes.len()];
            let end = (pos + sz).min(bytes.len());
            out.push_str(&stream.push(&bytes[pos..end]));
            pos = end;
            si += 1;
        }
        out.push_str(&stream.finish());
        prop_assert_eq!(out, String::from_utf8_lossy(&bytes).into_owned());
    }
}

fn frame_spec() -> impl Strategy<Value = (String, String)> {
    (
        prop::sample::select(vec!["", "content_block_delta", "message_delta", "message_stop", "ping"]).prop_map(String::from),
        prop_oneof!["[A-Za-z0-9_ ,.:\\[\\]{}\"-]{0,30}".prop_map(String::from), Just("{\"a\":1}".to_string()), Just("[DONE]".to_string()),],
    )
}

fn render_frames(frames: &[(String, String)], crlf: bool) -> String {
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut s = String::new();
    for (name, data) in frames {
        if !name.is_empty() {
            s.push_str("event: ");
            s.push_str(name);
            s.push_str(eol);
        }
        s.push_str("data: ");
        s.push_str(data);
        s.push_str(eol);
        s.push_str(eol);
    }
    s
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-003: `SseReader` produces the same frames regardless of how the
    /// stream text is split into chunks, and CRLF framing equals LF framing.
    #[test]
    fn prop_bug_003_sse_reader_chunk_split_invariant(
        frames in prop::collection::vec(frame_spec(), 0..5),
        sizes in prop::collection::vec(1usize..=5, 1..=10),
        crlf in any::<bool>(),
    ) {
        // Drop frames that carry neither a name nor data: a blank line closes
        // nothing, so they are not observable frames.
        let frames: Vec<(String, String)> = frames.into_iter().filter(|(n, d)| !n.is_empty() || !d.is_empty()).collect();
        let text = render_frames(&frames, crlf);
        let chars: Vec<char> = text.chars().collect();
        let mut reader = SseReader::new();
        let mut got = Vec::new();
        let mut pos = 0usize;
        let mut si = 0usize;
        while pos < chars.len() {
            let sz = sizes[si % sizes.len()];
            let end = (pos + sz).min(chars.len());
            let chunk: String = chars[pos..end].iter().collect();
            got.extend(reader.feed(&chunk));
            pos = end;
            si += 1;
        }
        if let Some(last) = reader.flush() {
            got.push(last);
        }
        prop_assert_eq!(&got, &frames);

        let mut one = SseReader::new();
        let mut whole = one.feed(&text);
        if let Some(last) = one.flush() {
            whole.push(last);
        }
        prop_assert_eq!(whole, got);
    }
}

// ---------------------------------------------------------------------------
// BUG-038: malformed / truncated tool-call JSON is never repaired into args
// ---------------------------------------------------------------------------

fn json_scalar() -> impl Strategy<Value = Value> {
    prop_oneof![any::<i64>().prop_map(Value::from), any::<bool>().prop_map(Value::from), "[a-zA-Z0-9 _.-]{0,10}".prop_map(Value::from), Just(Value::Null),]
}

fn json_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        json_scalar(),
        prop::collection::vec(json_scalar(), 0..4).prop_map(Value::Array),
        prop::collection::vec(("[a-z_]{1,8}", json_scalar()), 0..4).prop_map(|p| Value::Object(p.into_iter().collect())),
    ]
}

fn assert_strict_result(input: &str, out: &Value) {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        assert_eq!(out, &json!({}), "empty payload is the empty object");
        return;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(v)) => assert_eq!(out, &Value::Object(v), "valid object must parse verbatim: {trimmed:?}"),
        _ => {
            let obj = out.as_object().unwrap_or_else(|| panic!("non-object marker expected for {trimmed:?}, got {out}"));
            assert_eq!(obj.len(), 1, "marked payload must expose no fields: {out}");
            assert!(obj.contains_key(INVALID_TOOL_ARGUMENTS_KEY), "marker key expected: {out}");
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-038: `strict_tool_arguments` returns a JSON object verbatim; every
    /// non-object or malformed payload becomes a single-key marker and never
    /// exposes partially parsed fields.
    #[test]
    fn prop_bug_038_strict_tool_arguments_never_repairs(value in json_value(), pad in any::<bool>()) {
        let text = serde_json::to_string(&value).unwrap();
        let input = if pad { format!("  {text}\n") } else { text };
        let out = strict_tool_arguments(&input);
        assert_strict_result(&input, &out);
        if !matches!(value, Value::Object(_)) {
            prop_assert!(out.get(INVALID_TOOL_ARGUMENTS_KEY).and_then(Value::as_str).is_some());
        }
    }

    /// BUG-038: every truncated prefix of a generated tool-call argument object
    /// either parses as a complete JSON object or is marked — a cut-off
    /// `write`/`shell` payload never yields guessed arguments.
    #[test]
    fn prop_bug_038_truncated_tool_json_prefix_never_guessed(
        path in "[a-z0-9_./-]{1,16}",
        content in "[a-zA-Z0-9 \\n]{0,24}",
        cut_pick in any::<prop::sample::Index>(),
    ) {
        let full = json!({"path": path, "content": content}).to_string();
        let cut = cut_pick.index(full.len() + 1);
        let prefix = &full[..cut];
        let out = strict_tool_arguments(prefix);
        assert_strict_result(prefix, &out);
        // The dangerous fields of the full call never appear unless the prefix
        // is the complete object (in which case equality is the correct result).
        let trimmed = prefix.trim();
        if prefix != full && !trimmed.is_empty() && !serde_json::from_str::<Value>(trimmed).map(|v| v.is_object()).unwrap_or(false) {
            let obj = out.as_object().unwrap_or_else(|| panic!("output must be an object: {out}"));
            prop_assert!(!obj.contains_key("path") && !obj.contains_key("content"), "partial fields leaked: {}", out);
            prop_assert!(obj.contains_key(INVALID_TOOL_ARGUMENTS_KEY), "truncated payload must be marked: {}", out);
        }
        // Arbitrary same-shaped text never panics and honours the same contract.
        let arbitrary = format!("{{{prefix}");
        let out2 = strict_tool_arguments(&arbitrary);
        assert_strict_result(&arbitrary, &out2);
    }

    /// BUG-038: streaming a valid tool-call argument object split across
    /// arbitrary delta chunks yields exactly the parsed object.
    #[test]
    fn prop_bug_038_openai_tool_args_any_chunk_split(
        fields in prop::collection::vec(("[a-z_]{1,8}", "[a-zA-Z0-9 _.\\/-]{0,12}"), 0..4),
        sizes in prop::collection::vec(1usize..=5, 0..=6),
    ) {
        let obj = Value::Object(fields.into_iter().map(|(k, v)| (k, Value::from(v))).collect());
        let full = obj.to_string();
        let mut st = OpenAiStreamState::new();
        let mut evs = Vec::new();
        let mut pos = 0usize;
        let mut si = 0usize;
        let mut first = true;
        while pos < full.len() {
            let sz = if sizes.is_empty() { 1 } else { sizes[si % sizes.len()] };
            let end = (pos + sz).min(full.len());
            let piece = &full[pos..end];
            let chunk = if first {
                first = false;
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":piece}}]}}]})
            } else {
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":piece}}]}}]})
            };
            evs.extend(st.feed_chunk(&chunk.to_string()));
            pos = end;
            si += 1;
        }
        evs.extend(st.feed_chunk(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}).to_string()));
        let done: Vec<&StreamEvent> = evs.iter().filter(|e| matches!(e, StreamEvent::ToolCallDone { .. })).collect();
        prop_assert_eq!(done.len(), 1);
        match done[0] {
            StreamEvent::ToolCallDone { id, name, arguments } => {
                prop_assert_eq!(id.as_str(), "call_1");
                prop_assert_eq!(name.as_str(), "read");
                prop_assert_eq!(arguments, &obj);
            }
            _ => unreachable!(),
        }
    }

    /// BUG-038: `finish_reason=length` / `content_filter` drop partial tool
    /// calls entirely, and truncated streamed arguments are marked.
    #[test]
    fn prop_bug_038_openai_length_drops_partial_calls_and_truncation_is_marked(
        fields in prop::collection::vec(("[a-z_]{1,8}", "[a-zA-Z0-9 _.-]{0,12}"), 1..4),
        cut_pick in any::<prop::sample::Index>(),
        finish_reason in prop_oneof![Just("length"), Just("content_filter")],
    ) {
        let obj = Value::Object(fields.into_iter().map(|(k, v)| (k, Value::from(v))).collect());
        let full = obj.to_string();
        let cut = cut_pick.index(full.len() + 1);
        let prefix = &full[..cut];
        // 1) Truncated args + tool_calls finish -> marked, never guessed.
        let mut st = OpenAiStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_chunk(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_t","function":{"name":"write","arguments":prefix}}]}}]}).to_string()));
        evs.extend(st.feed_chunk(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}).to_string()));
        let done: Vec<&StreamEvent> = evs.iter().filter(|e| matches!(e, StreamEvent::ToolCallDone { .. })).collect();
        prop_assert_eq!(done.len(), 1);
        if let StreamEvent::ToolCallDone { arguments, .. } = done[0] {
            assert_strict_result(prefix, arguments);
        }
        // 2) Same partial call terminated by length/content_filter -> dropped.
        let mut st = OpenAiStreamState::new();
        let mut evs = Vec::new();
        evs.extend(st.feed_chunk(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_l","function":{"name":"write","arguments":prefix}}]}}]}).to_string()));
        evs.extend(st.feed_chunk(&json!({"choices":[{"delta":{},"finish_reason":finish_reason}]}).to_string()));
        prop_assert!(!evs.iter().any(|e| matches!(e, StreamEvent::ToolCallDone { .. })), "partial call must be dropped on {}", finish_reason);
        let expected = if finish_reason == "length" { FinishReason::Length } else { FinishReason::ContentFilter };
        prop_assert!(evs.iter().any(|e| matches!(e, StreamEvent::Finish { reason, .. } if *reason == expected)), "expected Finish({:?}) in {:?}", expected, evs);
    }

    /// BUG-038: the Anthropic stream path applies the same strict parse to
    /// assembled `input_json_delta` payloads (chunking is invariant; truncated
    /// input is marked, empty input is `{}`).
    #[test]
    fn prop_bug_038_anthropic_tool_input_strict_and_chunk_invariant(
        fields in prop::collection::vec(("[a-z_]{1,8}", "[a-zA-Z0-9 _.-]{0,12}"), 0..4),
        sizes in prop::collection::vec(1usize..=5, 0..=5),
        cut_pick in any::<prop::sample::Index>(),
    ) {
        let obj = Value::Object(fields.into_iter().map(|(k, v)| (k, Value::from(v))).collect());
        let full = obj.to_string();
        // Full payload split into deltas -> exact object.
        let mut st = AnthropicStreamState::new();
        let mut evs = st.feed_event("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_1","name":"read","input":{}}}"#);
        let mut pos = 0usize;
        let mut si = 0usize;
        while pos < full.len() {
            let sz = if sizes.is_empty() { 1 } else { sizes[si % sizes.len()] };
            let end = (pos + sz).min(full.len());
            let chunk = json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":&full[pos..end]}}).to_string();
            evs.extend(st.feed_event("content_block_delta", &chunk));
            pos = end;
            si += 1;
        }
        evs.extend(st.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        let done: Vec<&StreamEvent> = evs.iter().filter(|e| matches!(e, StreamEvent::ToolCallDone { .. })).collect();
        prop_assert_eq!(done.len(), 1);
        if let StreamEvent::ToolCallDone { arguments, .. } = done[0] {
            prop_assert_eq!(arguments, &obj);
        }
        // Truncated payload cut at an arbitrary char boundary -> strict contract.
        let cut = cut_pick.index(full.len() + 1);
        let prefix = &full[..cut];
        let mut st2 = AnthropicStreamState::new();
        let mut evs2 = st2.feed_event("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tu_2","name":"write","input":{}}}"#);
        if !prefix.is_empty() {
            let chunk = json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":prefix}}).to_string();
            evs2.extend(st2.feed_event("content_block_delta", &chunk));
        }
        evs2.extend(st2.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        let done2 = evs2.iter().find_map(|e| match e {
            StreamEvent::ToolCallDone { arguments, .. } => Some(arguments.clone()),
            _ => None,
        });
        let args = done2.expect("tool call done event");
        assert_strict_result(prefix, &args);
    }
}

// ---------------------------------------------------------------------------
// BUG-039: clean EOF before finish_reason / [DONE] is a retryable Transport error
// ---------------------------------------------------------------------------

async fn read_headers(sock: &mut tokio::net::TcpStream) {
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
}

async fn run_openai_sse(body: String) -> Result<Vec<Result<StreamEvent, LlmError>>, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else { return };
        read_headers(&mut sock).await;
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body.as_bytes()).await;
        let _ = sock.flush().await;
        let _ = sock.shutdown().await;
    });
    let p = OpenAiCompatProvider::new(format!("http://{addr}"), "k");
    let mut stream = p.stream(base_req("deepseek-chat"), CancellationToken::new()).await.map_err(|e| format!("establish: {e:?}"))?;
    let mut items = Vec::new();
    let collect = async {
        while let Some(item) = stream.next().await {
            items.push(item);
        }
    };
    tokio::time::timeout(Duration::from_secs(10), collect).await.map_err(|_| "stream timed out".to_string())?;
    server.abort();
    Ok(items)
}

async fn run_anthropic_sse(body: String) -> Result<Vec<Result<StreamEvent, LlmError>>, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let server = tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else { return };
        read_headers(&mut sock).await;
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body.as_bytes()).await;
        let _ = sock.flush().await;
        let _ = sock.shutdown().await;
    });
    let p = AnthropicProvider::new(format!("http://{addr}"), "k");
    let mut stream = p.stream(base_req("claude-test"), CancellationToken::new()).await.map_err(|e| format!("establish: {e:?}"))?;
    let mut items = Vec::new();
    let collect = async {
        while let Some(item) = stream.next().await {
            items.push(item);
        }
    };
    tokio::time::timeout(Duration::from_secs(10), collect).await.map_err(|_| "stream timed out".to_string())?;
    server.abort();
    Ok(items)
}

#[tokio::test]
async fn openai_nullable_delta_fields_preserve_content_and_trailing_usage() {
    let body = r#"data: {"choices":[{"delta":{"content":"A"}}]}

data: {"choices":[{"delta":{"content":"B","tool_calls":null}}]}

data: {"choices":[{"delta":{"content":"C","tool_calls":[]},"finish_reason":"stop"}]}

data: {"choices":null,"usage":{"prompt_tokens":12}}

data: [DONE]

"#;
    let items = run_openai_sse(body.to_string()).await.unwrap().into_iter().collect::<Result<Vec<_>, _>>().unwrap();
    assert!(
        matches!(
            &items[..],
            [StreamEvent::TextDelta {text: a}, StreamEvent::TextDelta {text: b}, StreamEvent::TextDelta {text: c},
             StreamEvent::Finish {reason: FinishReason::Stop, ..}, StreamEvent::Usage {usage}]
                if a == "A" && b == "B" && c == "C" && usage.input_tokens == 12
        ),
        "{items:?}"
    );
}

#[tokio::test]
async fn openai_sse_errors_discard_pending_calls_even_before_done_or_at_eof() {
    let pending = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"read","arguments":"{}"}}]}}]}"#;
    for ending in [
        "data: {\"error\":{\"code\":503}}\n\ndata: [DONE]\n\n",
        "data: {\"error\":{\"code\":502},\"choices\":[{\"finish_reason\":\"error\"}]}",
        "event: error\ndata: {\"message\":\"upstream disconnected\"}\n\ndata: [DONE]\n\n",
        "data: {\"choices\":[{\"finish_reason\":\"unknown_provider_error\"}]}\n\ndata: [DONE]\n\n",
        "data: {invalid\n\ndata: [DONE]\n\n",
    ] {
        let items = run_openai_sse(format!("{pending}\n\n{ending}")).await.unwrap();
        assert!(matches!(items.last(), Some(Err(_) | Ok(StreamEvent::Finish { reason: FinishReason::Error, .. }))), "{items:?}");
        assert!(!items.iter().any(|e| matches!(e, Ok(StreamEvent::ToolCallDone { .. }))), "{items:?}");
    }
}

#[tokio::test]
async fn anthropic_stream_cannot_finish_normally_after_context_limit_or_invalid_data() {
    let limit = r#"data: {"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}"#;
    let end = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let events = run_anthropic_sse(format!("{limit}\n\n{end}")).await.unwrap();
    assert!(matches!(events.last(), Some(Ok(StreamEvent::Finish { reason: FinishReason::Length, .. }))), "{events:?}");
    for malformed in ["event: content_block_delta\ndata: {invalid", "data: {\"error\":{\"message\":\"failed\"}}"] {
        let items = run_anthropic_sse(format!("{malformed}\n\n{end}")).await.unwrap();
        assert!(matches!(items.last(), Some(Err(_) | Ok(StreamEvent::Finish { reason: FinishReason::Error, .. }))), "{items:?}");
    }
}

#[derive(Clone, Debug)]
enum End {
    None,
    Finish(&'static str),
    Done,
}

fn openai_prefix_frame() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-z]{1,8}".prop_map(|t| format!("data: {}\n\n", json!({"choices":[{"delta":{"content": t}}]}))),
        Just(format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read","arguments":"{\"a\":1}"}}]}}]})
        )),
        Just(format!("data: {}\n\n", json!({"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":1}}))),
    ]
}

fn openai_ending() -> impl Strategy<Value = End> {
    prop_oneof![
        2 => Just(End::None),
        2 => prop::sample::select(vec!["stop", "length", "tool_calls", "content_filter"]).prop_map(End::Finish),
        2 => Just(End::Done),
    ]
}

fn anthropic_prefix_frame() -> impl Strategy<Value = String> {
    "[a-z]{1,8}".prop_map(|t| {
        format!("event: content_block_delta\ndata: {}\n\n", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":t}}))
    })
}

fn anthropic_ending() -> impl Strategy<Value = End> {
    prop_oneof![
        2 => Just(End::None),
        2 => Just(End::Finish("end_turn")),
        2 => Just(End::Done),
    ]
}

proptest! {
    #![proptest_config(net_cfg())]

    /// BUG-039: an OpenAI-compatible stream that closes cleanly before any
    /// `finish_reason` or `[DONE]` yields `Err(Transport)` with `retryable()`;
    /// a stream with a terminator yields a clean `Finish` and no error.
    #[test]
    fn prop_bug_039_openai_clean_eof_without_terminator_is_retryable(
        prefix in prop::collection::vec(openai_prefix_frame(), 0..4),
        ending in openai_ending(),
    ) {
        let mut body: String = prefix.concat();
        match ending {
            End::None => {}
            End::Finish(reason) => body.push_str(&format!("data: {}\n\n", json!({"choices":[{"delta":{},"finish_reason":reason}]}))),
            End::Done => body.push_str("data: [DONE]\n\n"),
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let items = rt.block_on(run_openai_sse(body)).expect("local server must accept");
        let complete = !matches!(ending, End::None);
        if complete {
            prop_assert!(items.iter().all(|i| i.is_ok()), "complete stream must not error: {:?}", items);
            let last = items.last().expect("at least a Finish item");
            prop_assert!(matches!(last, Ok(StreamEvent::Finish { .. })), "last item must be Finish: {:?}", last);
        } else {
            let last = items.last().expect("non-empty items");
            match last {
                Err(e) => {
                    prop_assert!(matches!(e, LlmError::Transport(_)), "expected Transport, got {:?}", e);
                    prop_assert!(e.retryable(), "unexpected EOF must be retryable");
                }
                other => prop_assert!(false, "expected a trailing Transport error, got {:?}", other),
            }
            prop_assert!(!items.iter().any(|i| matches!(i, Ok(StreamEvent::Finish { .. }))), "no Finish may be synthesized on clean EOF");
        }
    }

    /// BUG-039 (Anthropic wire): a stream ending before `message_stop` /
    /// `stop_reason` is a retryable Transport error; complete streams finish.
    #[test]
    fn prop_bug_039_anthropic_clean_eof_without_terminator_is_retryable(
        prefix in prop::collection::vec(anthropic_prefix_frame(), 0..4),
        ending in anthropic_ending(),
    ) {
        let mut body: String = prefix.concat();
        match ending {
            End::None => {}
            End::Finish(reason) => {
                body.push_str(&format!("event: message_delta\ndata: {}\n\n", json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":2}})))
            }
            End::Done => body.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let items = rt.block_on(run_anthropic_sse(body)).expect("local server must accept");
        let complete = !matches!(ending, End::None);
        if complete {
            prop_assert!(items.iter().all(|i| i.is_ok()), "complete stream must not error: {:?}", items);
            let last = items.last().expect("at least a Finish item");
            prop_assert!(matches!(last, Ok(StreamEvent::Finish { .. })), "last item must be Finish: {:?}", last);
        } else {
            let last = items.last().expect("non-empty items");
            match last {
                Err(e) => {
                    prop_assert!(matches!(e, LlmError::Transport(_)), "expected Transport, got {:?}", e);
                    prop_assert!(e.retryable(), "unexpected EOF must be retryable");
                }
                other => prop_assert!(false, "expected a trailing Transport error, got {:?}", other),
            }
            prop_assert!(!items.iter().any(|i| matches!(i, Ok(StreamEvent::Finish { .. }))), "no Finish may be synthesized on clean EOF");
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-041: cancellation mid-stream is a cancelled error, never a retryable
// failure, and the streamed prefix stays intact
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(net_cfg())]

    /// BUG-041: with arbitrary streamed deltas and a cancel fired after any
    /// number of observed deltas, the provider yields only a prefix of the
    /// deltas followed by the canonical cancelled error (`is_cancelled_error`,
    /// not retryable), promptly.
    #[test]
    fn prop_bug_041_cancel_mid_stream_yields_cancelled_error_with_prefix_text(
        deltas in prop::collection::vec("[a-z]{1,6}", 1..=4),
        cancel_at_raw in 0usize..=4,
    ) {
        let expected: Vec<String> = deltas;
        let cancel_at = cancel_at_raw.min(expected.len());
        let body: String = expected
            .iter()
            .map(|d| format!("data: {}\n\n", json!({"choices":[{"delta":{"content": d}}]})))
            .collect();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let outcome: Result<(), TestCaseError> = rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                read_headers(&mut sock).await;
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n").await;
                let _ = sock.write_all(body.as_bytes()).await;
                let _ = sock.flush().await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
            let p = OpenAiCompatProvider::new(format!("http://{addr}"), "k");
            let tok = CancellationToken::new();
            let mut stream = tokio::time::timeout(Duration::from_secs(5), p.stream(base_req("deepseek-chat"), tok.clone()))
                .await
                .map_err(|_| TestCaseError::fail("connect timed out"))?
                .map_err(|e| TestCaseError::fail(format!("stream establish failed: {e:?}")))?;
            let mut received: Vec<String> = Vec::new();
            while received.len() < cancel_at {
                match tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
                    Ok(Some(Ok(StreamEvent::TextDelta { text }))) => received.push(text),
                    other => return Err(TestCaseError::fail(format!("expected delta before cancel, got {other:?}"))),
                }
            }
            tok.cancel();
            let mut got_cancel = false;
            for _ in 0..64 {
                match tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
                    Ok(Some(Ok(StreamEvent::TextDelta { text }))) => received.push(text),
                    Ok(Some(Err(e))) => {
                        prop_assert!(is_cancelled_error(&e), "expected cancelled error, got {:?}", e);
                        prop_assert!(!e.retryable(), "cancellation must not be retryable");
                        got_cancel = true;
                        break;
                    }
                    other => return Err(TestCaseError::fail(format!("unexpected item after cancel: {other:?}"))),
                }
            }
            server.abort();
            prop_assert!(got_cancel, "stream must terminate with the cancelled error");
            prop_assert!(received.len() <= expected.len(), "cannot receive more deltas than streamed");
            prop_assert!(received.len() >= cancel_at, "already observed deltas must not be lost");
            prop_assert_eq!(&received, &expected[..received.len()]);
            Ok(())
        });
        outcome?;
    }
}

// ---------------------------------------------------------------------------
// BUG-053: normalized usage fields are disjoint and sum to prompt_tokens
// ---------------------------------------------------------------------------

fn openai_usage_case() -> impl Strategy<Value = (Value, u64, u64, u64, u64)> {
    // (usage JSON object, expected cache_read, prompt, completion, mode)
    (0u8..5, 0u64..5000, 0u64..5200, 0u64..5200, 0u64..2000).prop_map(|(mode, prompt, a, b, completion)| {
        let base = json!({"prompt_tokens": prompt, "completion_tokens": completion});
        let (mut usage, expected_read) = match mode {
            0 => (base, 0),
            1 => {
                let mut u = base;
                u["prompt_cache_hit_tokens"] = json!(a);
                (u, a.min(prompt))
            }
            2 => {
                let mut u = base;
                u["prompt_cache_miss_tokens"] = json!(a);
                (u, prompt.saturating_sub(a.min(prompt)))
            }
            3 => {
                let mut u = base;
                u["prompt_tokens_details"] = json!({"cached_tokens": a});
                (u, a.min(prompt))
            }
            _ => {
                let mut u = base;
                u["prompt_cache_hit_tokens"] = json!(a);
                u["prompt_cache_miss_tokens"] = json!(b);
                (u, a.min(prompt))
            }
        };
        if mode == 0 {
            usage["completion_tokens"] = json!(completion);
        }
        (usage, expected_read, prompt, completion, 0)
    })
}

fn usage_via_openai_stream(usage: &Value) -> Usage {
    let mut st = OpenAiStreamState::new();
    let chunk = json!({"choices": [], "usage": usage}).to_string();
    st.feed_chunk(&chunk)
        .into_iter()
        .find_map(|e| match e {
            StreamEvent::Usage { usage } => Some(usage),
            _ => None,
        })
        .expect("usage event")
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-053: OpenAI-style usage (inclusive `prompt_tokens`) is normalized to
    /// disjoint fields: uncached + cache_read + cache_creation == prompt_tokens,
    /// cache_read == min(cached, prompt) with the documented source precedence,
    /// cache_creation == 0 here, and output is preserved.
    #[test]
    fn prop_bug_053_openai_usage_fields_are_disjoint_and_sum_to_prompt(case in openai_usage_case()) {
        let (usage_json, expected_read, prompt, completion, _mode) = case;
        let u = usage_via_openai_stream(&usage_json);
        prop_assert_eq!(u.cache_read_tokens, expected_read);
        prop_assert_eq!(u.cache_creation_tokens, 0);
        prop_assert_eq!(u.input_tokens, prompt - expected_read);
        prop_assert_eq!(u.total_input(), prompt, "disjoint input fields must sum to the reported prompt total");
        prop_assert_eq!(u.output_tokens, completion);
        prop_assert!(u.cache_read_tokens <= prompt && u.input_tokens <= prompt);
    }

    /// BUG-053: arbitrary (even inconsistent) provider usage numbers still
    /// normalize to disjoint, non-negative fields whose sum equals the reported
    /// prompt total (saturating when cached > prompt), and calling parse twice
    /// is deterministic.
    #[test]
    fn prop_bug_053_openai_usage_never_double_counts(
        prompt in any::<u64>(),
        hit in any::<u64>(),
        miss in any::<u64>(),
        details in any::<u64>(),
        completion in any::<u64>(),
        use_hit in any::<bool>(),
        add_miss in any::<bool>(),
        add_details in any::<bool>(),
    ) {
        let mut usage = json!({"prompt_tokens": prompt, "completion_tokens": completion});
        if use_hit {
            usage["prompt_cache_hit_tokens"] = json!(hit);
        }
        if add_miss {
            usage["prompt_cache_miss_tokens"] = json!(miss);
        }
        if add_details {
            usage["prompt_tokens_details"] = json!({"cached_tokens": details});
        }
        let u = usage_via_openai_stream(&usage);
        prop_assert_eq!(u.total_input(), prompt, "total input must never exceed the provider's prompt_tokens");
        prop_assert_eq!(u.input_tokens.checked_add(u.cache_read_tokens).and_then(|v| v.checked_add(u.cache_creation_tokens)), Some(prompt));
        prop_assert_eq!(u.cache_read_tokens, {
            if use_hit {
                hit.min(prompt)
            } else if add_details {
                details.min(prompt)
            } else if add_miss {
                prompt.saturating_sub(miss.min(prompt))
            } else {
                0
            }
        });
        prop_assert_eq!(u.output_tokens, completion);
        prop_assert_eq!(&usage_via_openai_stream(&usage), &u);
    }

    /// BUG-053: Anthropic-style usage is already disjoint and is passed through
    /// verbatim; `total_input` is the exact sum.
    #[test]
    fn prop_bug_053_anthropic_usage_passthrough_and_total(
        input in 0u64..10_000,
        output in 0u64..10_000,
        cache_read in 0u64..10_000,
        cache_creation in 0u64..10_000,
    ) {
        let mut st = AnthropicStreamState::new();
        let start = json!({"type":"message_start","message":{"usage":{
            "input_tokens": input, "output_tokens": output,
            "cache_read_input_tokens": cache_read, "cache_creation_input_tokens": cache_creation
        }}});
        let evs = st.feed_event("message_start", &start.to_string());
        let u = evs.into_iter().find_map(|e| match e {
            StreamEvent::Usage { usage } => Some(usage),
            _ => None,
        }).expect("usage event");
        prop_assert_eq!(u.input_tokens, input);
        prop_assert_eq!(u.output_tokens, output);
        prop_assert_eq!(u.cache_read_tokens, cache_read);
        prop_assert_eq!(u.cache_creation_tokens, cache_creation);
        prop_assert_eq!(u.total_input(), input + cache_read + cache_creation);
        let mut st2 = AnthropicStreamState::new();
        let delta = json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens": output}});
        let u2 = st2.feed_event("message_delta", &delta.to_string()).into_iter().find_map(|e| match e {
            StreamEvent::Usage { usage } => Some(usage),
            _ => None,
        }).expect("delta usage");
        prop_assert_eq!(u2.output_tokens, output);
        prop_assert_eq!(u2.input_tokens, 0);
    }
}

// ---------------------------------------------------------------------------
// BUG-044 (stream + serde half): thinking signature is accumulated and the
// persisted Reasoning block round-trips with/without a signature
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-044: thinking_delta text and signature_delta fragments stream in
    /// order; concatenating the deltas reconstructs both the thinking text and
    /// the exact signature for any split.
    #[test]
    fn prop_bug_044_thinking_text_and_signature_stream_in_order(
        thinking in prop::collection::vec("[a-zA-Z ]{1,8}", 0..=4),
        sig_parts in prop::collection::vec("[A-Za-z0-9+/=]{1,10}", 1..=3),
    ) {
        let mut st = AnthropicStreamState::new();
        let mut evs = st.feed_event("content_block_start", r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#);
        for piece in &thinking {
            let d = json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking": piece}}).to_string();
            evs.extend(st.feed_event("content_block_delta", &d));
        }
        for piece in &sig_parts {
            let d = json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature": piece}}).to_string();
            evs.extend(st.feed_event("content_block_delta", &d));
        }
        evs.extend(st.feed_event("content_block_stop", r#"{"type":"content_block_stop","index":0}"#));
        let text: String = evs
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ReasoningDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let sig: String = evs
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ReasoningSignature { signature } => Some(signature.as_str()),
                _ => None,
            })
            .collect();
        prop_assert_eq!(&text, &thinking.concat());
        prop_assert_eq!(&sig, &sig_parts.concat());
    }

    /// BUG-044: `Block::Reasoning` serde omits `signature` when absent and
    /// round-trips arbitrary text + signature exactly; event payloads keep the
    /// same shape.
    #[test]
    fn prop_bug_044_reasoning_block_signature_serde_roundtrip(
        text in "[a-zA-Z0-9 \\n_-]{0,30}",
        signature in prop::option::of("[A-Za-z0-9+/=_-]{1,24}"),
    ) {
        let block = Block::Reasoning { text: text.clone(), signature: signature.clone() };
        let value = serde_json::to_value(&block).unwrap();
        match &signature {
            None => prop_assert!(value.get("signature").is_none(), "None signature must be omitted: {}", value),
            Some(sig) => prop_assert_eq!(value["signature"].as_str(), Some(sig.as_str())),
        }
        prop_assert_eq!(value["type"].as_str(), Some("reasoning"));
        prop_assert_eq!(value["text"].as_str(), Some(text.as_str()));
        let back: Block = serde_json::from_value(value).unwrap();
        prop_assert_eq!(&back, &block);
        // Message carrying the block round-trips unchanged.
        let msg = Message::assistant(vec![block.clone(), Block::text("answer")]);
        let json = serde_json::to_string(&msg).unwrap();
        let restored: Message = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(restored, msg);
    }
}

// ---------------------------------------------------------------------------
// BUG-041 (classification helper): cancelled errors are not retryable failures
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_041_cancelled_error_classification(msg in "[a-zA-Z ]{0,20}") {
        let cancelled = cancelled_error();
        prop_assert!(is_cancelled_error(&cancelled));
        prop_assert!(!cancelled.retryable(), "cancellation must never be retried");
        prop_assert_eq!(cancelled.class_name(), "unknown");
        // Provider-reported cancellation is recognized even when the token
        // itself has not been observed as cancelled.
        prop_assert!(is_cancelled_error(&LlmError::Unknown("cancelled".into())));
        // Nothing else is mistaken for cancellation.
        if msg != "cancelled" {
            prop_assert!(!is_cancelled_error(&LlmError::Unknown(msg.clone())), "msg={:?}", msg);
        }
        for err in [
            LlmError::RateLimit(msg.clone()),
            LlmError::Auth(msg.clone()),
            LlmError::BadRequest(msg.clone()),
            LlmError::ContextOverflow(msg.clone()),
            LlmError::Server(msg.clone()),
            LlmError::Timeout(msg.clone()),
            LlmError::Transport(msg.clone()),
            LlmError::Refusal(msg.clone()),
        ] {
            prop_assert!(!is_cancelled_error(&err));
        }
        // Transport / timeout / server / rate-limit are retryable, the rest are not.
        prop_assert!(LlmError::Transport(msg.clone()).retryable());
        prop_assert!(LlmError::Timeout(msg.clone()).retryable());
        prop_assert!(LlmError::Server(msg.clone()).retryable());
        prop_assert!(LlmError::RateLimit(msg.clone()).retryable());
        prop_assert!(!LlmError::Auth(msg.clone()).retryable());
        prop_assert!(!LlmError::BadRequest(msg.clone()).retryable());
        prop_assert!(!LlmError::ContextOverflow(msg.clone()).retryable());
        prop_assert!(!LlmError::Refusal(msg.clone()).retryable());
    }
}
