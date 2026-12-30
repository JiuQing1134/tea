//! Integration tests for the loopback capture proxy.
//!
//! Everything stays on 127.0.0.1: each test starts a tiny fake upstream on an
//! ephemeral port and points the proxy at it. No external network is used.

use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_capture::{channel_sink, jsonl_sink, start, CapturedExchange, ProxyConfig, ProxyHandle, ResponseSummary, Route, TokenUsage, ToolCall};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::Notify;

// ---------------------------------------------------------------------------
// Fake upstream
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

struct FakeResponse {
    status: u16,
    headers: Vec<(String, String)>,
    chunked: bool,
    /// `(delay_ms_before_chunk, data)` written in order.
    chunks: Vec<(u64, String)>,
    /// When set, the server pauses after flushing chunk 0 until notified (or 3 s).
    gate: Option<Arc<Notify>>,
}

impl FakeResponse {
    fn json(status: u16, body: impl Into<String>) -> Self {
        Self { status, headers: vec![("content-type".to_string(), "application/json".to_string())], chunked: false, chunks: vec![(0, body.into())], gate: None }
    }

    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".to_string(), "text/event-stream".to_string())],
            chunked: true,
            chunks: vec![(0, body.into())],
            gate: None,
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

struct FakeUpstream {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl FakeUpstream {
    async fn start(responder: impl Fn(&RecordedRequest) -> FakeResponse + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fake upstream");
        let addr = listener.local_addr().expect("fake upstream addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let responder: Arc<dyn Fn(&RecordedRequest) -> FakeResponse + Send + Sync> = Arc::new(responder);
        let (shutdown, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((mut stream, _)) = accepted else { continue };
                        let recorded = Arc::clone(&recorded);
                        let responder = Arc::clone(&responder);
                        tokio::spawn(async move {
                            let _ = stream.set_nodelay(true);
                            let Some(request) = read_recorded_request(&mut stream).await else { return };
                            let response = responder(&request);
                            recorded.lock().unwrap().push(request);
                            let _ = write_fake_response(&mut stream, &response).await;
                        });
                    }
                }
            }
        });
        Self { addr, requests, shutdown: Some(shutdown) }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for FakeUpstream {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

fn find_double_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn read_recorded_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = find_double_crlf(&buffer) {
            break position;
        }
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split_ascii_whitespace();
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.parse().unwrap_or(0);
        }
        headers.push((name.to_string(), value));
    }
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Some(RecordedRequest { method, target, headers, body })
}

async fn write_fake_response(stream: &mut TcpStream, response: &FakeResponse) -> std::io::Result<()> {
    let reason = reqwest::StatusCode::from_u16(response.status).ok().and_then(|code| code.canonical_reason()).unwrap_or("Status");
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", response.status);
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if response.chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    } else {
        let total: usize = response.chunks.iter().map(|(_, data)| data.len()).sum();
        head.push_str(&format!("Content-Length: {total}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.flush().await?;
    for (index, (delay_ms, data)) in response.chunks.iter().enumerate() {
        if index == 1 {
            if let Some(gate) = &response.gate {
                let _ = tokio::time::timeout(Duration::from_secs(3), gate.notified()).await;
            }
        }
        if *delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
        }
        if response.chunked {
            stream.write_all(format!("{:x}\r\n", data.len()).as_bytes()).await?;
            stream.write_all(data.as_bytes()).await?;
            stream.write_all(b"\r\n").await?;
        } else {
            stream.write_all(data.as_bytes()).await?;
        }
        stream.flush().await?;
    }
    if response.chunked {
        stream.write_all(b"0\r\n\r\n").await?;
        stream.flush().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Proxy helpers
// ---------------------------------------------------------------------------

fn proxy_for(routes: Vec<Route>) -> (ProxyHandle, UnboundedReceiver<CapturedExchange>) {
    let (sink, receiver) = channel_sink();
    let handle = start(ProxyConfig { bind: "127.0.0.1:0".parse().unwrap(), routes }, sink).expect("start capture proxy");
    (handle, receiver)
}

async fn next_exchange(receiver: &mut UnboundedReceiver<CapturedExchange>) -> CapturedExchange {
    tokio::time::timeout(Duration::from_secs(10), receiver.recv()).await.expect("timed out waiting for exchange").expect("sink channel closed")
}

fn route(name: &str, prefix: &str, upstream: impl Into<String>) -> Route {
    Route { name: name.to_string(), prefix: prefix.to_string(), upstream: upstream.into() }
}

// ---------------------------------------------------------------------------
// Routing, forwarding, capture
// ---------------------------------------------------------------------------

#[tokio::test]
async fn forwards_request_and_captures_json_exchange() {
    let upstream_body = json!({
        "id": "msg_1",
        "type": "message",
        "content": [{"type": "text", "text": "hi there — 你好"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 12, "output_tokens": 3}
    })
    .to_string();
    let upstream = FakeUpstream::start({
        let upstream_body = upstream_body.clone();
        move |_| FakeResponse::json(200, &upstream_body).header("x-upstream", "yes").header("set-cookie", "sid=topsecret")
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);

    let base = handle.route_url("claude").expect("route url");
    let request_body = json!({"model": "claude-test", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]}).to_string();
    let response = reqwest::Client::new()
        .post(format!("{base}/v1/messages?beta=true"))
        .header("x-api-key", "sk-test-secret")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "interleaved-thinking-2025-05-14")
        .header("content-type", "application/json")
        .header("x-custom", "kept")
        .body(request_body.clone())
        .send()
        .await
        .expect("send through proxy");
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers().get("content-type").and_then(|value| value.to_str().ok()), Some("application/json"));
    assert_eq!(response.headers().get("x-upstream").and_then(|value| value.to_str().ok()), Some("yes"));
    assert_eq!(response.headers().get("transfer-encoding").and_then(|value| value.to_str().ok()), Some("chunked"));
    assert_eq!(response.headers().get("connection").and_then(|value| value.to_str().ok()), Some("close"));
    let body_bytes = response.bytes().await.expect("read body");
    assert_eq!(&body_bytes[..], upstream_body.as_bytes(), "response bytes must match upstream exactly");

    // The upstream saw the prefix stripped, query preserved, auth forwarded,
    // hop-by-hop headers dropped and identity encoding negotiated.
    let recorded = upstream.requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].target, "/v1/messages?beta=true");
    assert_eq!(recorded[0].body, request_body.as_bytes());
    assert_eq!(recorded[0].header("x-api-key"), Some("sk-test-secret"));
    assert_eq!(recorded[0].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(recorded[0].header("anthropic-beta"), Some("interleaved-thinking-2025-05-14"));
    assert_eq!(recorded[0].header("x-custom"), Some("kept"));
    assert_eq!(recorded[0].header("accept-encoding"), Some("identity"));
    let upstream_host = upstream.addr.to_string();
    assert_eq!(recorded[0].header("host"), Some(upstream_host.as_str()));
    assert_eq!(recorded[0].header("connection"), None);
    assert!(recorded[0].header("content-length").is_some());

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.route, "claude");
    assert_eq!(exchange.method, "POST");
    assert_eq!(exchange.path, "/a/7f3c9d/v1/messages?beta=true");
    assert_eq!(exchange.upstream_url, format!("{}/v1/messages?beta=true", upstream.url()));
    assert_eq!(exchange.status, 200);
    assert!(!exchange.truncated);
    assert_eq!(exchange.error, None);
    assert!(exchange.ts_ms > 0);
    assert_eq!(exchange.request_body, request_body);
    assert_eq!(exchange.request_json, Some(recorded[0].json()));
    assert_eq!(exchange.response_body, upstream_body);
    assert_eq!(exchange.response_json, Some(serde_json::from_str::<Value>(&upstream_body).unwrap()));
    assert_eq!(exchange.provider_kind, "anthropic");
    assert_eq!(exchange.summary.text, "hi there — 你好");
    assert_eq!(exchange.summary.finish_reason.as_deref(), Some("end_turn"));
    assert_eq!(exchange.summary.usage, Some(TokenUsage { input_tokens: 12, output_tokens: 3, cache_read_tokens: 0, cache_write_tokens: 0 }));
    assert_eq!(exchange.summary.tool_calls, Vec::new());

    let masked = |headers: &[(String, String)], name: &str| headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.clone());
    assert_eq!(masked(&exchange.request_headers, "x-api-key").as_deref(), Some("***"));
    assert_eq!(masked(&exchange.request_headers, "anthropic-version").as_deref(), Some("2023-06-01"));
    assert_eq!(masked(&exchange.response_headers, "content-type").as_deref(), Some("application/json"));
    assert_eq!(masked(&exchange.response_headers, "set-cookie").as_deref(), Some("***"));
    assert_eq!(masked(&exchange.response_headers, "transfer-encoding"), None);
}

#[tokio::test]
async fn route_prefix_matches_exactly_without_remainder() {
    let upstream = FakeUpstream::start(|_| FakeResponse::json(200, "{}")).await;
    let (handle, mut exchanges) = proxy_for(vec![route("root", "/a/root", upstream.url())]);
    let response = reqwest::Client::new().get(format!("http://{}/a/root", handle.addr)).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let recorded = upstream.requests();
    assert_eq!(recorded[0].method, "GET");
    assert_eq!(recorded[0].target, "/");
    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.method, "GET");
    assert_eq!(exchange.path, "/a/root");
    assert_eq!(exchange.upstream_url, upstream.url());
    assert_eq!(exchange.request_body, "");
    assert_eq!(exchange.request_json, None);
    assert_eq!(exchange.response_json, Some(json!({})));
    assert_eq!(exchange.provider_kind, "other");
    assert_eq!(exchange.summary, ResponseSummary::default());
}

#[tokio::test]
async fn unknown_route_returns_404_without_capture() {
    let upstream = FakeUpstream::start(|_| FakeResponse::json(200, "{}")).await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);
    let client = reqwest::Client::new();

    let response = client.get(format!("http://{}/b/unknown/v1/messages", handle.addr)).send().await.unwrap();
    assert_eq!(response.status(), 404);

    // A prefix must end at a path boundary: "/a/7f3c9dX" does not match "/a/7f3c9d".
    let response = client.get(format!("http://{}/a/7f3c9dX/v1/messages", handle.addr)).send().await.unwrap();
    assert_eq!(response.status(), 404);

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(exchanges.try_recv().is_err(), "unknown routes must not reach the sink");
    assert!(upstream.requests().is_empty(), "unknown routes must not reach an upstream");
}

#[tokio::test]
async fn relays_upstream_error_status_passthrough() {
    let error_body = json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}).to_string();
    let upstream = FakeUpstream::start({
        let error_body = error_body.clone();
        move |request| {
            assert_eq!(request.header("x-api-key"), Some("sk-real"));
            FakeResponse::json(529, &error_body).header("x-request-id", "req_1")
        }
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);
    let base = handle.route_url("claude").unwrap();
    let response = reqwest::Client::new().post(format!("{base}/v1/messages")).header("x-api-key", "sk-real").body("{}").send().await.unwrap();
    assert_eq!(response.status(), 529);
    assert_eq!(response.headers().get("x-request-id").and_then(|value| value.to_str().ok()), Some("req_1"));
    assert_eq!(response.text().await.unwrap(), error_body);

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.status, 529);
    assert_eq!(exchange.response_body, error_body);
    assert_eq!(exchange.response_json, Some(serde_json::from_str::<Value>(&error_body).unwrap()));
    assert_eq!(exchange.error, None);
    assert!(!exchange.truncated);
    assert_eq!(exchange.summary, ResponseSummary::default());
}

#[tokio::test]
async fn upstream_connection_failure_returns_502_and_captures_error() {
    // Reserve an ephemeral port and drop the listener so connections are refused.
    let dead_addr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let (handle, mut exchanges) = proxy_for(vec![route("dead", "/a/dead", format!("http://{dead_addr}"))]);
    let base = handle.route_url("dead").unwrap();
    let response = reqwest::Client::new().post(format!("{base}/v1/messages")).body("{\"model\":\"x\"}").send().await.unwrap();
    assert_eq!(response.status(), 502);

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.status, 0);
    assert!(exchange.error.as_deref().is_some_and(|message| message.contains("upstream request failed")));
    assert_eq!(exchange.route, "dead");
    assert_eq!(exchange.path, "/a/dead/v1/messages");
    assert_eq!(exchange.upstream_url, format!("http://{dead_addr}/v1/messages"));
    assert_eq!(exchange.request_json, Some(json!({"model": "x"})));
    assert_eq!(exchange.response_body, "");
    assert_eq!(exchange.response_json, None);
    assert_eq!(exchange.response_headers, Vec::new());
    assert_eq!(exchange.summary, ResponseSummary::default());
}

#[tokio::test]
async fn strips_hop_by_hop_headers_and_accepts_chunked_request_bodies() {
    let upstream = FakeUpstream::start(|_| {
        FakeResponse::json(200, r#"{"content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}"#)
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);

    let mut stream = TcpStream::connect(handle.addr).await.unwrap();
    let body = "{\"model\":\"claude-x\",\"messages\":[]}";
    let split = 10;
    let request = format!(
        "POST /a/7f3c9d/v1/messages?beta=true HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Connection: keep-alive, x-hop-by-hop\r\n\
         X-Hop-By-Hop: drop-me\r\n\
         Proxy-Connection: keep-alive\r\n\
         Transfer-Encoding: chunked\r\n\
         X-Kept: yes\r\n\
         Content-Type: application/json\r\n\
         \r\n\
         {:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        split,
        &body[..split],
        body.len() - split,
        &body[split..]
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response)).await.expect("response timed out").unwrap();
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "unexpected response: {response}");
    assert!(response.to_ascii_lowercase().contains("transfer-encoding: chunked"));
    assert!(response.ends_with("0\r\n\r\n"));

    let recorded = upstream.requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].target, "/v1/messages?beta=true");
    assert_eq!(String::from_utf8(recorded[0].body.clone()).unwrap(), body);
    assert_eq!(recorded[0].header("x-kept"), Some("yes"));
    assert_eq!(recorded[0].header("content-type"), Some("application/json"));
    assert_eq!(recorded[0].header("x-hop-by-hop"), None);
    assert_eq!(recorded[0].header("proxy-connection"), None);
    assert_eq!(recorded[0].header("connection"), None);
    let upstream_host = upstream.addr.to_string();
    assert_eq!(recorded[0].header("host"), Some(upstream_host.as_str()), "host must be rewritten to the upstream");

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.request_body, body);
    assert_eq!(exchange.request_json, Some(json!({"model": "claude-x", "messages": []})));
    assert_eq!(exchange.request_headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("x-kept")).map(|(_, value)| value.as_str()), Some("yes"));
    assert_eq!(exchange.status, 200);
    assert_eq!(exchange.summary.text, "ok");
}

// ---------------------------------------------------------------------------
// Streaming + provider summaries
// ---------------------------------------------------------------------------

const ANTHROPIC_SSE_CHUNK1: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-x","content":[],"stop_reason":null,"usage":{"input_tokens":100,"output_tokens":1,"cache_read_input_tokens":20,"cache_creation_input_tokens":5}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think..."}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-abc"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hel"}}

"#;

const ANTHROPIC_SSE_CHUNK2: &str = r#"event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lo"}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"bash","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"command\":"}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"ls -la\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":2}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":50}}

event: message_stop
data: {"type":"message_stop"}

"#;

#[tokio::test]
async fn streams_anthropic_sse_incrementally_and_summarizes() {
    let gate = Arc::new(Notify::new());
    let upstream = FakeUpstream::start({
        let gate = Arc::clone(&gate);
        move |_| FakeResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "text/event-stream".to_string())],
            chunked: true,
            chunks: vec![(0, ANTHROPIC_SSE_CHUNK1.to_string()), (0, ANTHROPIC_SSE_CHUNK2.to_string())],
            gate: Some(Arc::clone(&gate)),
        }
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);
    let url = format!("{}/v1/messages", handle.route_url("claude").unwrap());
    let mut response =
        reqwest::Client::new().post(url).header("content-type", "application/json").body("{\"model\":\"claude-x\",\"stream\":true}").send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers().get("content-type").and_then(|value| value.to_str().ok()), Some("text/event-stream"));

    // The first SSE frame must reach us while the upstream is still gated;
    // a buffering proxy would only deliver bytes after the server times out.
    let mut first = String::new();
    while !first.contains("message_start") {
        let chunk = tokio::time::timeout(Duration::from_secs(5), response.chunk())
            .await
            .expect("timed out waiting for the first SSE chunk")
            .expect("chunk read failed")
            .expect("stream ended before message_start");
        first.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    assert!(!first.contains("message_delta"), "proxy buffered the stream: {first}");
    gate.notify_one();

    let mut rest = Vec::new();
    while let Some(chunk) = response.chunk().await.expect("chunk read failed") {
        rest.extend_from_slice(&chunk);
    }
    let body = format!("{first}{}", String::from_utf8(rest).unwrap());
    let full = format!("{ANTHROPIC_SSE_CHUNK1}{ANTHROPIC_SSE_CHUNK2}");
    assert_eq!(body, full);

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.provider_kind, "anthropic");
    assert_eq!(exchange.status, 200);
    assert_eq!(exchange.response_body, full);
    assert_eq!(exchange.response_json, None);
    assert!(!exchange.truncated);
    assert_eq!(exchange.error, None);
    assert_eq!(exchange.summary.text, "Hello");
    assert_eq!(exchange.summary.reasoning.as_deref(), Some("Let me think..."));
    assert_eq!(exchange.summary.reasoning_signature.as_deref(), Some("sig-abc"));
    assert_eq!(exchange.summary.finish_reason.as_deref(), Some("tool_use"));
    assert_eq!(exchange.summary.tool_calls, vec![ToolCall { id: "toolu_1".to_string(), name: "bash".to_string(), arguments: json!({"command": "ls -la"}) }]);
    assert_eq!(exchange.summary.usage, Some(TokenUsage { input_tokens: 100, output_tokens: 50, cache_read_tokens: 20, cache_write_tokens: 5 }));
    assert!(exchange.response_headers.iter().any(|(name, value)| name == "content-type" && value.contains("text/event-stream")));
}

#[tokio::test]
async fn summarizes_openai_responses_sse_and_appends_to_upstream_base_path() {
    let sse = r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_1","status":"in_progress","output":[]}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"Hello"}

event: response.output_text.delta
data: {"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":" there"}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":2,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"shell","arguments":""}}

event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":2,"delta":"{\"cmd\":"}

event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":2,"delta":"\"ls\"}"}

event: response.function_call_arguments.done
data: {"type":"response.function_call_arguments.done","item_id":"fc_1","output_index":2,"arguments":"{\"cmd\":\"ls\"}"}

event: response.output_item.done
data: {"type":"response.output_item.done","output_index":2,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"shell","arguments":"{\"cmd\":\"ls\"}"}}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[{"id":"rs_1","type":"reasoning","summary":[{"type":"summary_text","text":"checking files"}]},{"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Hello there","annotations":[]}]},{"id":"fc_1","type":"function_call","call_id":"call_1","name":"shell","arguments":"{\"cmd\":\"ls\"}"}],"usage":{"input_tokens":30,"output_tokens":12,"total_tokens":42,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":5}}}}

"#;
    let upstream = FakeUpstream::start({
        let sse = sse.to_string();
        move |_| FakeResponse::sse(&sse)
    })
    .await;
    // The upstream carries a base path that must be preserved in front of the
    // remainder of the client path (Codex-style provider URL).
    let (handle, mut exchanges) = proxy_for(vec![route("codex", "/a/c0dex", format!("{}/provider/v1", upstream.url()))]);
    let url = format!("{}/responses", handle.route_url("codex").unwrap());
    let response = reqwest::Client::new()
        .post(url)
        .header("authorization", "Bearer codex-token")
        .header("openai-beta", "responses=v1")
        .header("content-type", "application/json")
        .body("{\"model\":\"gpt-5-codex\",\"stream\":true,\"input\":[]}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), sse);

    let recorded = upstream.requests();
    assert_eq!(recorded[0].target, "/provider/v1/responses");
    assert_eq!(recorded[0].header("authorization"), Some("Bearer codex-token"));
    assert_eq!(recorded[0].header("openai-beta"), Some("responses=v1"));

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.route, "codex");
    assert_eq!(exchange.upstream_url, format!("{}/provider/v1/responses", upstream.url()));
    assert_eq!(exchange.provider_kind, "openai-responses");
    assert_eq!(exchange.response_body, sse);
    assert_eq!(exchange.response_json, None);
    assert_eq!(exchange.summary.text, "Hello there");
    assert_eq!(exchange.summary.reasoning.as_deref(), Some("checking files"));
    assert_eq!(exchange.summary.finish_reason.as_deref(), Some("completed"));
    assert_eq!(exchange.summary.tool_calls, vec![ToolCall { id: "fc_1".to_string(), name: "shell".to_string(), arguments: json!({"cmd": "ls"}) }]);
    assert_eq!(exchange.summary.usage, Some(TokenUsage { input_tokens: 30, output_tokens: 12, cache_read_tokens: 4, cache_write_tokens: 0 }));
}

#[tokio::test]
async fn summarizes_openai_chat_completions_stream() {
    let sse = r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant","content":"Hel"},"finish_reason":null}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"lo"},"finish_reason":null}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Paris\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":9,"completion_tokens":3,"total_tokens":12,"prompt_tokens_details":{"cached_tokens":2}}}

data: [DONE]

"#;
    let upstream = FakeUpstream::start({
        let sse = sse.to_string();
        move |request| {
            assert_eq!(request.header("x-api-key"), Some("sk-chat"));
            assert_eq!(request.json(), json!({"model": "gpt-4.1", "stream": true, "messages": [{"role": "user", "content": "weather?"}]}));
            FakeResponse::sse(&sse)
        }
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("chat", "/a/chat", upstream.url())]);
    let url = format!("{}/v1/chat/completions", handle.route_url("chat").unwrap());
    let response = reqwest::Client::new()
        .post(url)
        .header("x-api-key", "sk-chat")
        .header("content-type", "application/json")
        .body("{\"model\":\"gpt-4.1\",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":\"weather?\"}]}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), sse);

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.provider_kind, "openai-chat");
    assert_eq!(exchange.response_body, sse);
    assert_eq!(exchange.response_json, None);
    assert_eq!(exchange.summary.text, "Hello");
    assert_eq!(exchange.summary.reasoning, None);
    assert_eq!(exchange.summary.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(exchange.summary.tool_calls, vec![ToolCall { id: "call_1".to_string(), name: "get_weather".to_string(), arguments: json!({"city": "Paris"}) }]);
    assert_eq!(exchange.summary.usage, Some(TokenUsage { input_tokens: 9, output_tokens: 3, cache_read_tokens: 2, cache_write_tokens: 0 }));
}

#[tokio::test]
async fn summarizes_openai_chat_completions_non_stream() {
    let response_json = json!({
        "id": "chatcmpl-2",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Hi!",
                "reasoning_content": "short thought",
                "tool_calls": [{"id": "call_9", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"x.txt\"}"}}]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7, "prompt_tokens_details": {"cached_tokens": 1}}
    });
    let upstream_body = response_json.to_string();
    let upstream = FakeUpstream::start({
        let upstream_body = upstream_body.clone();
        move |_| FakeResponse::json(200, &upstream_body)
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("chat", "/a/chat", upstream.url())]);
    let url = format!("{}/v1/chat/completions", handle.route_url("chat").unwrap());
    let response = reqwest::Client::new().post(url).body("{\"model\":\"gpt-4.1\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}").send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), upstream_body);

    let exchange = next_exchange(&mut exchanges).await;
    assert_eq!(exchange.provider_kind, "openai-chat");
    assert_eq!(exchange.response_body, upstream_body);
    assert_eq!(exchange.response_json, Some(response_json));
    assert_eq!(exchange.summary.text, "Hi!");
    assert_eq!(exchange.summary.reasoning.as_deref(), Some("short thought"));
    assert_eq!(exchange.summary.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(exchange.summary.tool_calls, vec![ToolCall { id: "call_9".to_string(), name: "read_file".to_string(), arguments: json!({"path": "x.txt"}) }]);
    assert_eq!(exchange.summary.usage, Some(TokenUsage { input_tokens: 5, output_tokens: 2, cache_read_tokens: 1, cache_write_tokens: 0 }));
}

// ---------------------------------------------------------------------------
// Header masking, client disconnect, JsonlSink, handle lifecycle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn masks_sensitive_request_and_response_headers() {
    let upstream =
        FakeUpstream::start(|_| FakeResponse::json(200, "{\"ok\":true}").header("set-cookie", "session=response-secret").header("x-trace", "visible")).await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);
    let base = handle.route_url("claude").unwrap();
    let response = reqwest::Client::new()
        .post(format!("{base}/v1/messages"))
        .header("authorization", "Bearer request-secret")
        .header("x-api-key", "sk-ant-secret")
        .header("api-key", "azure-secret")
        .header("cookie", "sid=request-secret")
        .header("proxy-authorization", "Basic cHJveHk=")
        .header("anthropic-version", "2023-06-01")
        .header("x-visible", "ok")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    // Relay to the client is not masked; only the captured copy is.
    assert_eq!(response.headers().get("set-cookie").and_then(|value| value.to_str().ok()), Some("session=response-secret"));

    // The upstream received the real credentials.
    let recorded = upstream.requests();
    assert_eq!(recorded[0].header("authorization"), Some("Bearer request-secret"));
    assert_eq!(recorded[0].header("x-api-key"), Some("sk-ant-secret"));
    assert_eq!(recorded[0].header("api-key"), Some("azure-secret"));
    assert_eq!(recorded[0].header("cookie"), Some("sid=request-secret"));
    // proxy-authorization is a hop-by-hop proxy-* header and is never forwarded.
    assert_eq!(recorded[0].header("proxy-authorization"), None);

    let exchange = next_exchange(&mut exchanges).await;
    let request_headers = exchange.request_headers;
    let lookup = |headers: &[(String, String)], name: &str| headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.clone());
    for name in ["authorization", "x-api-key", "api-key", "cookie", "proxy-authorization"] {
        assert_eq!(lookup(&request_headers, name).as_deref(), Some("***"), "request header {name} should be masked");
    }
    assert_eq!(lookup(&request_headers, "x-visible").as_deref(), Some("ok"));
    assert_eq!(lookup(&request_headers, "anthropic-version").as_deref(), Some("2023-06-01"));

    let response_headers = exchange.response_headers;
    assert_eq!(lookup(&response_headers, "set-cookie").as_deref(), Some("***"));
    assert_eq!(lookup(&response_headers, "x-trace").as_deref(), Some("visible"));

    let leaked: Vec<&str> =
        request_headers.iter().chain(response_headers.iter()).map(|(_, value)| value.as_str()).filter(|value| value.contains("secret")).collect();
    assert!(leaked.is_empty(), "captured headers leaked sensitive values: {leaked:?}");
}

#[tokio::test]
async fn client_disconnect_mid_stream_marks_exchange_truncated() {
    let gate = Arc::new(Notify::new());
    let upstream = FakeUpstream::start({
        let gate = Arc::clone(&gate);
        move |_| FakeResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "text/event-stream".to_string())],
            chunked: true,
            chunks: vec![
                (0, "data: {\"type\":\"message_start\",\"message\":{}}\n\n".to_string()),
                (150, "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_string()),
                (150, "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"one\"}}\n\n".to_string()),
                (150, "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"two\"}}\n\n".to_string()),
                (150, "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"three\"}}\n\n".to_string()),
                (150, "data: {\"type\":\"message_stop\"}\n\n".to_string()),
            ],
            gate: Some(Arc::clone(&gate)),
        }
    })
    .await;
    let (handle, mut exchanges) = proxy_for(vec![route("claude", "/a/7f3c9d", upstream.url())]);
    let url = format!("{}/v1/messages", handle.route_url("claude").unwrap());
    let mut response = reqwest::Client::new().post(url).body("{\"stream\":true}").send().await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), response.chunk())
        .await
        .expect("timed out waiting for first chunk")
        .expect("chunk read failed")
        .expect("stream ended early");
    assert!(std::str::from_utf8(&first).unwrap().contains("message_start"));
    drop(response);
    gate.notify_one();

    let exchange = next_exchange(&mut exchanges).await;
    assert!(exchange.truncated, "expected a truncated exchange, got {exchange:?}");
    assert!(exchange.error.is_some());
    assert_eq!(exchange.status, 200);
    assert_eq!(exchange.provider_kind, "anthropic");
    assert!(exchange.response_body.contains("message_start"));
    assert!(!exchange.response_body.contains("message_stop"));
}

#[tokio::test]
async fn jsonl_sink_writes_one_valid_json_line_per_exchange() {
    let upstream = FakeUpstream::start(|request| {
        if request.target.starts_with("/v1/messages") {
            FakeResponse::json(
                200,
                r#"{"content":[{"type":"text","text":"first"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
            )
        } else {
            FakeResponse::json(
                200,
                r#"{"id":"resp","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"second"}]}],"usage":{"input_tokens":2,"output_tokens":3}}"#,
            )
        }
    })
    .await;
    let dir = std::env::temp_dir().join(format!("tea-capture-test-{}-{}", std::process::id(), unique_suffix()));
    let path = dir.join("captures.jsonl");
    let sink = jsonl_sink(&path).expect("open jsonl sink");
    let handle = start(
        ProxyConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            routes: vec![route("claude", "/a/claude", upstream.url()), route("codex", "/a/codex", upstream.url())],
        },
        sink,
    )
    .expect("start proxy");
    let client = reqwest::Client::new();

    let first = client.post(format!("{}/v1/messages", handle.route_url("claude").unwrap())).body("{\"a\":1}").send().await.unwrap();
    assert_eq!(first.status(), 200);
    assert!(first.text().await.unwrap().contains("first"));
    let second = client.post(format!("{}/responses", handle.route_url("codex").unwrap())).body("{\"b\":2}").send().await.unwrap();
    assert_eq!(second.status(), 200);
    assert!(second.text().await.unwrap().contains("second"));

    // The sink runs after the response is flushed; wait until both lines land.
    let mut contents = String::new();
    for _ in 0..200 {
        contents = std::fs::read_to_string(&path).unwrap_or_default();
        if contents.lines().count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);

    let lines: Vec<&str> = contents.lines().collect();
    assert_eq!(lines.len(), 2, "expected exactly one JSON line per exchange: {contents}");
    let exchanges: Vec<CapturedExchange> = lines.iter().map(|line| serde_json::from_str(line).expect("each line must be a valid CapturedExchange")).collect();
    let claude = exchanges.iter().find(|exchange| exchange.route == "claude").expect("claude exchange");
    assert_eq!(claude.provider_kind, "anthropic");
    assert_eq!(claude.request_json, Some(json!({"a": 1})));
    assert_eq!(claude.summary.text, "first");
    let codex = exchanges.iter().find(|exchange| exchange.route == "codex").expect("codex exchange");
    assert_eq!(codex.provider_kind, "openai-responses");
    assert_eq!(codex.request_json, Some(json!({"b": 2})));
    assert_eq!(codex.summary.text, "second");
    assert_eq!(codex.summary.finish_reason.as_deref(), Some("completed"));
}

static UNIQUE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_suffix() -> u64 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_nanos() as u64).unwrap_or(0);
    nanos ^ UNIQUE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[tokio::test]
async fn handle_exposes_urls_names_and_releases_port_on_stop() {
    let (sink, _receiver) = channel_sink();
    let handle = start(
        ProxyConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            routes: vec![route("claude", "/a/7f3c9d", "https://api.anthropic.com"), route("codex", "/a/1b2c3d/", "https://api.commandcode.ai/provider/v1")],
        },
        sink,
    )
    .expect("start proxy");
    assert_eq!(handle.addr.ip().to_string(), "127.0.0.1");
    assert_ne!(handle.addr.port(), 0);
    assert_eq!(handle.names(), vec!["claude".to_string(), "codex".to_string()]);
    assert_eq!(handle.route_url("claude"), Some(format!("http://{}/a/7f3c9d", handle.addr)));
    // A trailing slash on the configured prefix is normalized away.
    assert_eq!(handle.route_url("codex"), Some(format!("http://{}/a/1b2c3d", handle.addr)));
    assert_eq!(handle.route_url("missing"), None);
    assert!(handle.is_running());

    let addr = handle.addr;
    handle.stop();
    assert!(!handle.is_running());
    // Stopping again is a no-op, and the listening port is free for reuse.
    handle.stop();
    let rebound = std::net::TcpListener::bind(addr).expect("port should be released after stop");
    drop(rebound);
}

#[test]
fn start_rejects_invalid_routes_and_busy_ports() {
    let (sink, _receiver) = channel_sink();
    let bind = "127.0.0.1:0".parse().unwrap();

    let bad_prefix = start(ProxyConfig { bind, routes: vec![route("a", "a/x", "https://example.com")] }, sink.clone());
    assert!(bad_prefix.is_err());

    let duplicate_names =
        start(ProxyConfig { bind, routes: vec![route("a", "/a/1", "https://example.com"), route("a", "/a/2", "https://example.com")] }, sink.clone());
    assert!(duplicate_names.is_err());

    let bad_upstream = start(ProxyConfig { bind, routes: vec![route("a", "/a/1", "ftp://example.com")] }, sink.clone());
    assert!(bad_upstream.is_err());

    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = occupied.local_addr().unwrap();
    let result = start(ProxyConfig { bind: busy, routes: Vec::new() }, sink);
    assert!(result.is_err(), "binding an occupied port must fail");
}
