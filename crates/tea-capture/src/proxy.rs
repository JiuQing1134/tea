//! Loopback HTTP capture proxy.
//!
//! Each configured [`Route`] owns a path prefix (for example `/a/7f3c9d`).
//! Clients are pointed at `http://127.0.0.1:<port><prefix>`; matching requests
//! are forwarded to the route's upstream with the prefix stripped, the response
//! is streamed back incrementally (SSE chunks are flushed as they arrive), and
//! one [`CapturedExchange`] is handed to the [`ExchangeSink`].
//!
//! One request is served per client connection: responses always carry
//! `Connection: close`.

use crate::http::{self, RequestError};
use crate::sink::ExchangeSink;
use crate::summary;
use crate::types::CapturedExchange;
use futures_util::StreamExt;
use reqwest::header::{HeaderName, HeaderValue, ACCEPT_ENCODING, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

/// Time allowed to establish the TCP/TLS connection to the upstream.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed for a client to deliver the complete request head and body.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// Pause after a transient `accept` error so the loop cannot spin.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);
/// Replacement value for sensitive headers in captured exchanges.
const MASKED_HEADER_VALUE: &str = "***";
/// Header names whose values are masked before capture.
const SENSITIVE_HEADERS: &[&str] = &["authorization", "x-api-key", "api-key", "cookie", "proxy-authorization", "set-cookie"];

/// One proxied route: requests whose path starts with `prefix` are forwarded
/// to `upstream` with the prefix stripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// Stable route name used by [`ProxyHandle::route_url`].
    pub name: String,
    /// Path prefix that selects this route, e.g. `/a/7f3c9d`.
    pub prefix: String,
    /// Upstream base URL, e.g. `https://api.anthropic.com` or
    /// `https://api.commandcode.ai/provider/v1`.
    pub upstream: String,
}

/// Configuration for [`start`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    /// Loopback address to listen on. Use port `0` for an ephemeral port.
    pub bind: SocketAddr,
    /// Routes served by the proxy.
    pub routes: Vec<Route>,
}

/// Running capture proxy. Dropping the handle stops the proxy.
pub struct ProxyHandle {
    /// Actual bound listen address (with the resolved ephemeral port).
    pub addr: SocketAddr,
    routes: Arc<RouteTable>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    thread_id: Option<std::thread::ThreadId>,
    running: Arc<AtomicBool>,
}

impl ProxyHandle {
    /// Loopback base URL for `route_name`, e.g. `http://127.0.0.1:PORT/a/7f3c9d`.
    pub fn route_url(&self, route_name: &str) -> Option<String> {
        let prefix = self.routes.prefix_for(route_name)?;
        Some(format!("http://{}{}", loopback_authority(self.addr), prefix))
    }

    /// Configured route names, in configuration order.
    pub fn names(&self) -> Vec<String> {
        self.routes.entries.iter().map(|entry| entry.route.name.clone()).collect()
    }

    /// True until the accept loop has exited.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Stop accepting connections, abort in-flight exchanges, and release the
    /// listening port. Idempotent; also invoked from `Drop`.
    pub fn stop(&self) {
        if let Some(sender) = take_locked(&self.shutdown) {
            let _ = sender.send(());
        }
        let on_proxy_thread = self.thread_id.is_some_and(|id| std::thread::current().id() == id);
        if !on_proxy_thread {
            if let Some(thread) = take_locked(&self.thread) {
                let _ = thread.join();
            }
        }
        self.running.store(false, Ordering::SeqCst);
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn take_locked<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    let mut guard: MutexGuard<'_, Option<T>> = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.take()
}

fn normalize_prefix(prefix: &str) -> Result<String, String> {
    if !prefix.starts_with('/') {
        return Err(format!("route prefix must start with '/': {prefix:?}"));
    }
    if prefix.contains(['?', '#']) || prefix.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return Err(format!("route prefix contains invalid characters: {prefix:?}"));
    }
    let trimmed = prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

fn strip_route_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix == "/" {
        return Some(path);
    }
    let rest = path.strip_prefix(prefix)?;
    if rest.is_empty() || rest.starts_with('/') {
        Some(rest)
    } else {
        None
    }
}

#[derive(Debug)]
struct RouteEntry {
    route: Route,
    prefix: String,
}

#[derive(Debug)]
struct RouteTable {
    entries: Vec<RouteEntry>,
    /// Indices into `entries`, longest prefix first.
    by_length: Vec<usize>,
}

impl RouteTable {
    fn new(routes: &[Route]) -> Result<Self, String> {
        let mut entries = Vec::with_capacity(routes.len());
        let mut names = HashSet::new();
        for route in routes {
            if route.name.trim().is_empty() {
                return Err("route name must not be empty".to_string());
            }
            if !names.insert(route.name.as_str()) {
                return Err(format!("duplicate route name: {}", route.name));
            }
            let prefix = normalize_prefix(&route.prefix)?;
            let upstream = reqwest::Url::parse(&route.upstream).map_err(|err| format!("route `{}` has invalid upstream URL: {err}", route.name))?;
            if !matches!(upstream.scheme(), "http" | "https") || upstream.host_str().is_none() {
                return Err(format!("route `{}` upstream must be an absolute http(s) URL", route.name));
            }
            if upstream.query().is_some() || upstream.fragment().is_some() {
                return Err(format!("route `{}` upstream must not contain a query or fragment", route.name));
            }
            entries.push(RouteEntry { route: route.clone(), prefix });
        }
        let mut by_length: Vec<usize> = (0..entries.len()).collect();
        by_length.sort_by(|&a, &b| entries[b].prefix.len().cmp(&entries[a].prefix.len()).then(a.cmp(&b)));
        Ok(Self { entries, by_length })
    }

    fn prefix_for(&self, route_name: &str) -> Option<&str> {
        self.entries.iter().find(|entry| entry.route.name == route_name).map(|entry| entry.prefix.as_str())
    }

    /// Match `target` (path plus optional `?query`) against the routes and
    /// build the full upstream URL for the longest matching prefix.
    fn match_target(&self, target: &str) -> Option<(&Route, String)> {
        let (path, query) = match target.find('?') {
            Some(index) => (&target[..index], &target[index..]),
            None => (target, ""),
        };
        for &index in &self.by_length {
            let entry = &self.entries[index];
            let Some(remainder) = strip_route_prefix(path, &entry.prefix) else {
                continue;
            };
            let mut upstream_url = String::with_capacity(entry.route.upstream.len() + remainder.len() + query.len());
            upstream_url.push_str(entry.route.upstream.trim_end_matches('/'));
            upstream_url.push_str(remainder);
            upstream_url.push_str(query);
            return Some((&entry.route, upstream_url));
        }
        None
    }
}

/// Start the capture proxy and return once the listening socket is bound.
///
/// The accept loop runs on a dedicated thread with its own Tokio runtime, so
/// callers may invoke `start` from synchronous or asynchronous code.
pub fn start(config: ProxyConfig, sink: ExchangeSink) -> Result<ProxyHandle, String> {
    let routes = Arc::new(RouteTable::new(&config.routes)?);
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| format!("build upstream HTTP client: {err}"))?;
    let listener = std::net::TcpListener::bind(config.bind).map_err(|err| format!("bind {}: {err}", config.bind))?;
    let addr = listener.local_addr().map_err(|err| format!("resolve bound address: {err}"))?;
    listener.set_nonblocking(true).map_err(|err| format!("set listener non-blocking: {err}"))?;

    let (shutdown_sender, shutdown_receiver) = oneshot::channel();
    let running = Arc::new(AtomicBool::new(true));
    let state = Arc::new(ProxyState { routes: Arc::clone(&routes), client, sink });
    let thread_running = Arc::clone(&running);
    let thread = std::thread::Builder::new()
        .name("tea-capture-proxy".to_string())
        .spawn(move || {
            run_proxy_thread(listener, state, shutdown_receiver);
            thread_running.store(false, Ordering::SeqCst);
        })
        .map_err(|err| format!("spawn proxy thread: {err}"))?;
    let thread_id = thread.thread().id();
    Ok(ProxyHandle { addr, routes, shutdown: Mutex::new(Some(shutdown_sender)), thread: Mutex::new(Some(thread)), thread_id: Some(thread_id), running })
}

fn run_proxy_thread(listener: std::net::TcpListener, state: Arc<ProxyState>, shutdown: oneshot::Receiver<()>) {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("tea-capture-worker").enable_all().build();
    let Ok(runtime) = runtime else {
        eprintln!("tea-capture: failed to start proxy runtime");
        return;
    };
    runtime.block_on(async move {
        match TcpListener::from_std(listener) {
            Ok(listener) => accept_loop(listener, state, shutdown).await,
            Err(err) => eprintln!("tea-capture: failed to register listener: {err}"),
        }
    });
    // Dropping the runtime here unregisters the listener and aborts any
    // in-flight connection tasks before the thread exits.
}

struct ProxyState {
    routes: Arc<RouteTable>,
    client: reqwest::Client,
    sink: ExchangeSink,
}

async fn accept_loop(listener: TcpListener, state: Arc<ProxyState>, mut shutdown: oneshot::Receiver<()>) {
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _peer)) => {
                    let state = Arc::clone(&state);
                    tokio::spawn(async move { handle_connection(stream, state).await });
                }
                Err(_) => tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await,
            },
        }
    }
}

async fn handle_connection(mut stream: TcpStream, state: Arc<ProxyState>) {
    let _ = stream.set_nodelay(true);
    let request = match tokio::time::timeout(REQUEST_READ_TIMEOUT, http::read_request(&mut stream)).await {
        Ok(Ok(request)) => request,
        Ok(Err(RequestError::Closed)) => return,
        Ok(Err(RequestError::Io(err))) => {
            eprintln!("tea-capture: client read error: {err}");
            return;
        }
        Ok(Err(RequestError::BadRequest(message))) => {
            let _ = http::write_error_response(&mut stream, 400, message).await;
            return;
        }
        Ok(Err(RequestError::TooLarge(message))) => {
            let _ = http::write_error_response(&mut stream, 413, message).await;
            return;
        }
        Err(_) => {
            let _ = http::write_error_response(&mut stream, 408, "timed out reading request").await;
            return;
        }
    };

    let Some((route, upstream_url)) = state.routes.match_target(&request.target) else {
        let _ = http::write_error_response(&mut stream, 404, "no capture route matches this path").await;
        return;
    };

    let started = Instant::now();
    let request_body = String::from_utf8_lossy(&request.body).into_owned();
    let request_json = parse_json(&request_body);
    let provider_kind = summary::detect_provider_kind(&request.target, &request.headers, request_json.as_ref());
    let exchange = CapturedExchange {
        ts_ms: now_unix_ms(),
        route: route.name.clone(),
        method: request.method.clone(),
        path: request.target.clone(),
        upstream_url: upstream_url.clone(),
        request_headers: mask_headers(&request.headers),
        request_body,
        request_json,
        provider_kind,
        ..CapturedExchange::default()
    };

    let parsed_upstream = match reqwest::Url::parse(&upstream_url) {
        Ok(url) => url,
        Err(err) => {
            fail_exchange(&mut stream, &state.sink, exchange, started, format!("invalid upstream URL: {err}")).await;
            return;
        }
    };
    let method = match reqwest::Method::from_bytes(request.method.as_bytes()) {
        Ok(method) => method,
        Err(_) => {
            let _ = http::write_error_response(&mut stream, 400, "invalid request method").await;
            return;
        }
    };

    let tokens = connection_tokens(&request.headers);
    let mut builder = state.client.request(method, parsed_upstream);
    for (name, value) in &request.headers {
        if !forward_request_header(name, &tokens) {
            continue;
        }
        let (Ok(header_name), Ok(header_value)) = (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_str(value)) else {
            continue;
        };
        builder = builder.header(header_name, header_value);
    }
    builder = builder.header(ACCEPT_ENCODING, "identity");

    let response = match builder.body(request.body).send().await {
        Ok(response) => response,
        Err(err) => {
            let message = format!("upstream request failed: {}", err.without_url());
            fail_exchange(&mut stream, &state.sink, exchange, started, message).await;
            return;
        }
    };
    relay_response(&mut stream, response, exchange, &request.method, &state.sink, started).await;
}

async fn fail_exchange(stream: &mut TcpStream, sink: &ExchangeSink, mut exchange: CapturedExchange, started: Instant, message: String) {
    let _ = http::write_error_response(stream, 502, "upstream request failed").await;
    exchange.status = 0;
    exchange.error = Some(message);
    exchange.elapsed_ms = elapsed_ms(started);
    sink(exchange);
}

async fn relay_response(
    stream: &mut TcpStream,
    response: reqwest::Response,
    mut exchange: CapturedExchange,
    method: &str,
    sink: &ExchangeSink,
    started: Instant,
) {
    let status = response.status().as_u16();
    let upstream_headers: Vec<(String, String)> =
        response.headers().iter().map(|(name, value)| (name.as_str().to_string(), header_value_string(value))).collect();
    let content_type = response.headers().get(CONTENT_TYPE).map(header_value_string);
    exchange.status = status;
    exchange.response_headers = mask_headers(&upstream_headers);

    let body_forbidden = method.eq_ignore_ascii_case("HEAD") || status == 204 || status == 304 || (100..200).contains(&status);
    let head = build_response_head(status, &upstream_headers, body_forbidden);

    let mut body_bytes: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut error: Option<String> = None;

    let head_written = stream.write_all(&head).await.is_ok() && stream.flush().await.is_ok();
    if !head_written {
        truncated = true;
        error = Some("client disconnected before response headers were sent".to_string());
    } else if !body_forbidden {
        let mut body_stream = response.bytes_stream();
        while let Some(item) = body_stream.next().await {
            match item {
                Ok(chunk) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    body_bytes.extend_from_slice(&chunk);
                    if write_chunk(stream, &chunk).await.is_err() {
                        truncated = true;
                        error = Some("client disconnected mid-response".to_string());
                        break;
                    }
                }
                Err(err) => {
                    truncated = true;
                    error = Some(format!("upstream stream failed: {}", err.without_url()));
                    break;
                }
            }
        }
        if !truncated && (stream.write_all(b"0\r\n\r\n").await.is_err() || stream.flush().await.is_err()) {
            truncated = true;
            error = Some("client disconnected before response completed".to_string());
        }
    }

    let response_body = String::from_utf8_lossy(&body_bytes).into_owned();
    let content_type = content_type.as_deref();
    let event_stream = summary::is_event_stream(content_type, &response_body);
    exchange.summary = summary::summarize(&exchange.provider_kind, content_type, &response_body);
    if !event_stream {
        exchange.response_json = parse_json(&response_body);
    }
    exchange.response_body = response_body;
    exchange.truncated = truncated;
    exchange.error = error;
    exchange.elapsed_ms = elapsed_ms(started);
    sink(exchange);
}

fn parse_json(body: &str) -> Option<Value> {
    let trimmed = body.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

fn now_unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)).unwrap_or(0)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn header_value_string(value: &HeaderValue) -> String {
    match value.to_str() {
        Ok(text) => text.to_string(),
        Err(_) => String::from_utf8_lossy(value.as_bytes()).into_owned(),
    }
}

fn is_sensitive_header(name: &str) -> bool {
    SENSITIVE_HEADERS.iter().any(|sensitive| name.eq_ignore_ascii_case(sensitive))
}

fn mask_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| if is_sensitive_header(name) { (name.clone(), MASKED_HEADER_VALUE.to_string()) } else { (name.clone(), value.clone()) })
        .collect()
}

fn is_hop_by_hop_header(lower_name: &str) -> bool {
    matches!(lower_name, "connection" | "keep-alive" | "te" | "trailer" | "transfer-encoding" | "upgrade") || lower_name.starts_with("proxy-")
}

/// Lower-cased header names listed in `Connection` headers (RFC 9110
/// hop-by-hop extensions).
fn connection_tokens(headers: &[(String, String)]) -> Vec<String> {
    let mut tokens = Vec::new();
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("connection") {
            tokens.extend(value.split(',').map(|token| token.trim().to_ascii_lowercase()).filter(|token| !token.is_empty()));
        }
    }
    tokens
}

/// Whether a client request header is forwarded to the upstream.
fn forward_request_header(name: &str, connection_tokens: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "host" | "content-length" | "expect" | "accept-encoding") {
        return false;
    }
    if is_hop_by_hop_header(&lower) {
        return false;
    }
    !connection_tokens.iter().any(|token| token == &lower)
}

/// Whether an upstream response header is relayed to the client.
fn relay_response_header(name: &str, connection_tokens: &[String], keep_content_length: bool) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "content-length" {
        return keep_content_length;
    }
    if is_hop_by_hop_header(&lower) {
        return false;
    }
    !connection_tokens.iter().any(|token| token == &lower)
}

fn build_response_head(status: u16, headers: &[(String, String)], body_forbidden: bool) -> Vec<u8> {
    let reason = reqwest::StatusCode::from_u16(status).ok().and_then(|code| code.canonical_reason()).unwrap_or("");
    let tokens = connection_tokens(headers);
    let keep_content_length = body_forbidden && status != 204;
    let mut head = Vec::with_capacity(512);
    head.extend_from_slice(format!("HTTP/1.1 {status} {reason}\r\n").as_bytes());
    for (name, value) in headers {
        if !relay_response_header(name, &tokens, keep_content_length) {
            continue;
        }
        head.extend_from_slice(name.as_bytes());
        head.extend_from_slice(b": ");
        head.extend_from_slice(value.as_bytes());
        head.extend_from_slice(b"\r\n");
    }
    if !body_forbidden {
        head.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
    }
    head.extend_from_slice(b"Connection: close\r\n\r\n");
    head
}

async fn write_chunk(stream: &mut TcpStream, chunk: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(chunk.len() + 20);
    frame.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
    frame.extend_from_slice(chunk);
    frame.extend_from_slice(b"\r\n");
    stream.write_all(&frame).await?;
    stream.flush().await
}

fn loopback_authority(addr: SocketAddr) -> String {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => format!("127.0.0.1:{}", addr.port()),
        IpAddr::V6(ip) if ip.is_unspecified() => format!("[::1]:{}", addr.port()),
        _ => addr.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(name: &str, prefix: &str, upstream: &str) -> Route {
        Route { name: name.to_string(), prefix: prefix.to_string(), upstream: upstream.to_string() }
    }

    #[test]
    fn rejects_invalid_route_configs() {
        assert!(RouteTable::new(&[route("a", "no-slash", "https://example.com")]).unwrap_err().contains("must start with '/'"));
        assert!(RouteTable::new(&[route("a", "/a?x", "https://example.com")]).is_err());
        assert!(RouteTable::new(&[route("a", "/a/1", "not a url")]).is_err());
        assert!(RouteTable::new(&[route("a", "/a/1", "ftp://example.com")]).is_err());
        assert!(RouteTable::new(&[route("a", "/a/1", "https://example.com?x=1")]).is_err());
        assert!(RouteTable::new(&[route("", "/a/1", "https://example.com")]).is_err());
        assert!(RouteTable::new(&[route("a", "/a/1", "https://example.com"), route("a", "/a/2", "https://example.com")]).is_err());
        assert!(RouteTable::new(&[]).unwrap().match_target("/x").is_none());
    }

    #[test]
    fn matches_and_strips_longest_prefix() {
        let table = RouteTable::new(&[
            route("anthropic", "/a/7f3c9d", "https://api.anthropic.com"),
            route("codex", "/a/c0dex/", "https://api.commandcode.ai/provider/v1"),
            route("nested", "/a/7f3c9d/extra", "http://127.0.0.1:9/base/"),
        ])
        .unwrap();

        let (matched, url) = table.match_target("/a/7f3c9d/v1/messages?beta=true").unwrap();
        assert_eq!(matched.name, "anthropic");
        assert_eq!(url, "https://api.anthropic.com/v1/messages?beta=true");

        let (matched, url) = table.match_target("/a/c0dex/responses").unwrap();
        assert_eq!(matched.name, "codex");
        assert_eq!(url, "https://api.commandcode.ai/provider/v1/responses");

        let (matched, url) = table.match_target("/a/7f3c9d/extra/thing?q=1").unwrap();
        assert_eq!(matched.name, "nested");
        assert_eq!(url, "http://127.0.0.1:9/base/thing?q=1");

        let (matched, url) = table.match_target("/a/7f3c9d").unwrap();
        assert_eq!(matched.name, "anthropic");
        assert_eq!(url, "https://api.anthropic.com");

        assert!(table.match_target("/a/7f3c9dX/v1").is_none());
        assert!(table.match_target("/b/7f3c9d/v1").is_none());
        assert_eq!(table.prefix_for("codex"), Some("/a/c0dex"));
        assert_eq!(table.prefix_for("missing"), None);
    }

    #[test]
    fn masks_sensitive_headers_case_insensitively() {
        let headers = vec![
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("X-Api-Key".to_string(), "sk".to_string()),
            ("API-KEY".to_string(), "az".to_string()),
            ("Cookie".to_string(), "a=b".to_string()),
            ("Proxy-Authorization".to_string(), "Basic x".to_string()),
            ("Set-Cookie".to_string(), "sid=1".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];
        let masked = mask_headers(&headers);
        assert!(masked[..6].iter().all(|(_, value)| value == "***"));
        assert_eq!(masked[6], ("Content-Type".to_string(), "application/json".to_string()));
    }

    #[test]
    fn filters_hop_by_hop_and_connection_listed_headers() {
        let tokens = connection_tokens(&[("Connection".to_string(), "Keep-Alive, X-Custom-Hop".to_string()), ("X-Other".to_string(), "1".to_string())]);
        assert_eq!(tokens, vec!["keep-alive".to_string(), "x-custom-hop".to_string()]);
        for blocked in [
            "Host",
            "Connection",
            "Content-Length",
            "Transfer-Encoding",
            "Keep-Alive",
            "Proxy-Connection",
            "Proxy-Authorization",
            "Upgrade",
            "TE",
            "Trailer",
            "Expect",
            "Accept-Encoding",
            "X-Custom-Hop",
        ] {
            assert!(!forward_request_header(blocked, &tokens), "{blocked} should not be forwarded");
        }
        for kept in ["Authorization", "x-api-key", "anthropic-version", "anthropic-beta", "openai-beta", "session_id", "Content-Type", "X-Other"] {
            assert!(forward_request_header(kept, &tokens), "{kept} should be forwarded");
        }
        assert!(relay_response_header("Content-Type", &tokens, false));
        assert!(!relay_response_header("Content-Length", &tokens, false));
        assert!(relay_response_header("Content-Length", &tokens, true));
        assert!(!relay_response_header("Transfer-Encoding", &tokens, false));
        assert!(!relay_response_header("Connection", &tokens, false));
        assert!(!relay_response_header("Keep-Alive", &tokens, false));
        assert!(!relay_response_header("X-Custom-Hop", &tokens, false));
        assert!(relay_response_header("Set-Cookie", &tokens, false));
    }

    #[test]
    fn builds_chunked_response_head_and_strips_upstream_framing() {
        let headers = vec![
            ("content-type".to_string(), "text/event-stream".to_string()),
            ("content-length".to_string(), "42".to_string()),
            ("transfer-encoding".to_string(), "chunked".to_string()),
            ("connection".to_string(), "keep-alive".to_string()),
            ("set-cookie".to_string(), "a=b".to_string()),
        ];
        let head = String::from_utf8(build_response_head(200, &headers, false)).unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(head.contains("content-type: text/event-stream\r\n"));
        assert!(head.contains("set-cookie: a=b\r\n"));
        assert!(!head.contains("content-length"));
        assert!(!head.contains("transfer-encoding"));
        assert!(head.contains("Transfer-Encoding: chunked\r\n"));
        assert!(!head.contains("keep-alive"));
        assert!(head.ends_with("Connection: close\r\n\r\n"));

        let head = String::from_utf8(build_response_head(204, &headers, true)).unwrap();
        assert!(head.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(!head.contains("Transfer-Encoding"));
        assert!(!head.contains("content-length"));
        assert!(head.ends_with("Connection: close\r\n\r\n"));

        let head = String::from_utf8(build_response_head(304, &headers, true)).unwrap();
        assert!(head.contains("content-length: 42\r\n"));
        assert!(!head.contains("Transfer-Encoding"));
    }

    #[test]
    fn parses_json_only_for_real_json_bodies() {
        assert_eq!(parse_json("  {\"a\": 1}"), Some(serde_json::json!({"a": 1})));
        assert_eq!(parse_json(""), None);
        assert_eq!(parse_json("not json"), None);
    }

    #[test]
    fn loopback_authority_replaces_unspecified_binds() {
        assert_eq!(loopback_authority("127.0.0.1:8080".parse().unwrap()), "127.0.0.1:8080");
        assert_eq!(loopback_authority("0.0.0.0:8080".parse().unwrap()), "127.0.0.1:8080");
        assert_eq!(loopback_authority("[::]:8080".parse().unwrap()), "[::1]:8080");
        assert_eq!(loopback_authority("[::1]:8080".parse().unwrap()), "[::1]:8080");
    }
}
