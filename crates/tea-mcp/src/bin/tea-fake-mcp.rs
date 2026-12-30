//! Deterministic MCP server test double.
//!
//! Modes:
//! - default: stdio (newline-delimited JSON-RPC 2.0). `initialize` sends a
//!   server→client `ping` first; `tools/list` page 1 = echo/fail/slow/
//!   was_ping_answered/die/trigger_list_changed/drop_session + `nextCursor:
//!   "page2"`; page 2 = big. `trigger_list_changed` sends
//!   `notifications/tools/list_changed` and switches `tools/list` to also
//!   include `late_tool`. `--env-tool` additionally exposes `get_env` (returns
//!   the value of a variable in the server process, or `(unset)`) and
//!   `get_cwd` (returns the server process working directory).
//! - `--http <addr>`: Streamable HTTP server on `<addr>` (`127.0.0.1:0` picks a
//!   free port; prints `LISTENING <addr>`). Same JSON-RPC surface over
//!   `POST /mcp` (SSE responses, `Mcp-Session-Id` header, one server→client
//!   `ping` during initialize), `GET /mcp` (SSE notification stream),
//!   `DELETE /mcp` (session teardown). `trigger_list_changed` notifies the GET
//!   stream; `drop_session` invalidates the session so the next request gets
//!   HTTP 404 (client re-initializes).
//! - `--counter-file <path>`: stdio only; additionally exposes `bump_and_sleep`
//!   which appends one line to `<path>` (an observable side effect) before
//!   sleeping, used to test at-most-once `tools/call` execution on retry.
//! - `--oauth` (with `--http`): require `Authorization: Bearer <token>` on
//!   `/mcp` (401 + `WWW-Authenticate: Bearer resource_metadata="..."`),
//!   serve `/.well-known/oauth-protected-resource`,
//!   `/.well-known/oauth-authorization-server`, `POST /register`,
//!   `GET /authorize` (auto-approve, 302), `POST /token` (authorization_code +
//!   PKCE S256, refresh_token). `--oauth-ttl <secs>` sets token lifetime.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tea_mcp::oauth::{base64url, pkce_challenge};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Shared tool catalogue
// ---------------------------------------------------------------------------

fn page1_tools(triggered: bool) -> Vec<Value> {
    let mut tools = vec![
        json!({"name": "echo", "description": "Echo text back", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}),
        json!({"name": "fail", "description": "Always fails", "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "slow", "description": "Sleeps then answers", "inputSchema": {"type": "object", "properties": {"ms": {"type": "integer"}}}}),
        json!({"name": "was_ping_answered", "description": "Reports whether the client answered the server ping", "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "die", "description": "Exits the server process immediately without responding (crash simulation)", "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "trigger_list_changed", "description": "Sends notifications/tools/list_changed and adds late_tool to tools/list", "inputSchema": {"type": "object", "properties": {}}}),
        json!({"name": "drop_session", "description": "Invalidates the current HTTP session (next request returns HTTP 404)", "inputSchema": {"type": "object", "properties": {}}}),
    ];
    if triggered {
        tools.push(json!({"name": "late_tool", "description": "Added after list_changed", "inputSchema": {"type": "object", "properties": {}}}));
    }
    tools
}

/// Extra tools exposed only when the server is started with `--env-tool`
/// (used to verify that configured `env`/`cwd` reach the spawned process
/// without changing the default tool catalogue).
fn env_tools() -> Vec<Value> {
    vec![
        json!({"name": "get_env", "description": "Returns the value of an environment variable in the server process (or \"(unset)\")", "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}}),
        json!({"name": "get_cwd", "description": "Returns the working directory of the server process", "inputSchema": {"type": "object", "properties": {}}}),
    ]
}

const PAGE2_TOOLS: &[(&str, &str)] = &[("big", "Returns a large text")];

fn big_tool() -> Value {
    json!({"name": "big", "description": "Returns a large text", "inputSchema": {"type": "object", "properties": {"n": {"type": "integer"}}}})
}

// ---------------------------------------------------------------------------
// stdio mode
// ---------------------------------------------------------------------------

fn stdio_send(v: &Value) {
    let s = serde_json::to_string(v).unwrap_or_default();
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{s}");
    let _ = out.flush();
}

fn stdio_main(env_tool: bool, counter_file: Option<std::path::PathBuf>) {
    let stdin = std::io::stdin();
    let mut ping_answered = false;
    let mut sent_ping = false;
    let mut triggered = false;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(method) = msg.get("method").and_then(|m| m.as_str()) else {
            if msg.get("id").and_then(|i| i.as_str()) == Some("srv-ping-1") {
                ping_answered = msg.get("result").is_some();
            }
            continue;
        };
        let Some(id) = msg.get("id").cloned() else {
            continue; // notification from client
        };
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        match method {
            "initialize" => {
                if !sent_ping {
                    stdio_send(&json!({"jsonrpc": "2.0", "id": "srv-ping-1", "method": "ping"}));
                    sent_ping = true;
                }
                stdio_send(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": params.get("protocolVersion").cloned().unwrap_or_else(|| json!("2025-06-18")),
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "fake-mcp", "version": "0.1.0"}
                    }
                }));
            }
            "tools/list" => {
                if params.get("cursor").and_then(|c| c.as_str()) == Some("page2") {
                    stdio_send(
                        &json!({"jsonrpc": "2.0", "id": id, "result": {"tools": PAGE2_TOOLS.iter().map(|(n, d)| json!({"name": n, "description": d, "inputSchema": {"type": "object", "properties": {"n": {"type": "integer"}}}})).collect::<Vec<_>>()}}),
                    );
                } else {
                    let mut tools = page1_tools(triggered);
                    if env_tool {
                        tools.extend(env_tools());
                    }
                    if counter_file.is_some() {
                        tools.push(json!({"name": "bump_and_sleep", "description": "Appends a line to the counter file, then sleeps", "inputSchema": {"type": "object", "properties": {"ms": {"type": "integer"}}}}));
                    }
                    stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools, "nextCursor": "page2"}}));
                }
            }
            "tools/call" => {
                let tool = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match tool {
                    "echo" => {
                        let text = args.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": format!("echo: {text}")}]}}));
                    }
                    "fail" => {
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "boom"}], "isError": true}}));
                    }
                    "slow" => {
                        let ms = args.get("ms").and_then(|m| m.as_u64()).unwrap_or(5000);
                        std::thread::sleep(Duration::from_millis(ms));
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "slow done"}]}}));
                    }
                    "big" => {
                        let n = args.get("n").and_then(|m| m.as_u64()).unwrap_or(50_000) as usize;
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "x".repeat(n)}]}}));
                    }
                    "was_ping_answered" => {
                        let text = if ping_answered { "yes" } else { "no" };
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}}));
                    }
                    "trigger_list_changed" => {
                        triggered = true;
                        stdio_send(&json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed", "params": {}}));
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "list_changed sent"}]}}));
                    }
                    "drop_session" => {
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "dropped (stdio has no session)"}]}}));
                    }
                    "late_tool" => {
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "late"}]}}));
                    }
                    "get_env" => {
                        let key = args.get("name").and_then(|n| n.as_str()).unwrap_or("");
                        let text = std::env::var(key).unwrap_or_else(|_| "(unset)".to_string());
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}}));
                    }
                    "get_cwd" => {
                        let text = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_else(|e| format!("(error: {e})"));
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}}));
                    }
                    "bump_and_sleep" => {
                        if let Some(path) = &counter_file {
                            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                                let _ = writeln!(f, "call");
                                let _ = f.flush();
                            }
                        }
                        let ms = args.get("ms").and_then(|m| m.as_u64()).unwrap_or(5000);
                        std::thread::sleep(Duration::from_millis(ms));
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": "bumped"}]}}));
                    }
                    "die" => {
                        std::process::exit(1);
                    }
                    other => {
                        stdio_send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": format!("unknown tool: {other}")}}));
                    }
                }
            }
            other => {
                stdio_send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("method not found: {other}")}}));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP mode
// ---------------------------------------------------------------------------

#[derive(Default)]
struct AuthCode {
    client_id: String,
    redirect_uri: String,
    challenge: String,
}

struct HttpSession {
    triggered: bool,
    ping_answered: bool,
    notif_tx: tokio::sync::broadcast::Sender<()>,
}

#[derive(Default)]
struct OAuthState {
    clients: HashMap<String, Vec<String>>,
    codes: HashMap<String, AuthCode>,
    access: HashMap<String, u64>,
    refresh: HashMap<String, String>,
    seq: u64,
}

struct ServerState {
    addr: String,
    oauth: bool,
    oauth_ttl: u64,
    sessions: HashMap<String, HttpSession>,
    oauth_state: OAuthState,
    session_seq: u64,
}

impl ServerState {
    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }
}

struct HttpReq {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

async fn read_request(stream: &mut TcpStream) -> Option<HttpReq> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp)).await.ok()?.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let mut lines = head.split("\r\n");
            let first = lines.next()?;
            let mut parts = first.split_whitespace();
            let method = parts.next()?.to_string();
            let target = parts.next()?;
            let (path, query) = match target.split_once('?') {
                Some((p, q)) => (p.to_string(), q.to_string()),
                None => (target.to_string(), String::new()),
            };
            let mut headers = HashMap::new();
            for l in lines {
                if let Some((k, v)) = l.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            let content_len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            let mut body = buf[pos + 4..].to_vec();
            while body.len() < content_len {
                let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut tmp)).await.ok()?.ok()?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&tmp[..n]);
            }
            body.truncate(content_len);
            return Some(HttpReq { method, path, query, headers, body });
        }
        if buf.len() > 1_000_000 {
            return None;
        }
    }
}

async fn write_response(stream: &mut TcpStream, status: &str, content_type: Option<&str>, extra: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    if let Some(ct) = content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
}

async fn write_json(stream: &mut TcpStream, status: &str, extra: &[(&str, String)], body: &Value) {
    write_response(stream, status, Some("application/json"), extra, serde_json::to_string(body).unwrap_or_default().as_bytes()).await;
}

/// Write a `text/event-stream` response carrying `frames` as SSE `message`
/// events, then close the connection.
async fn write_sse(stream: &mut TcpStream, frames: &[Value], extra: &[(&str, String)]) {
    let mut head = String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    for f in frames {
        let line = format!("event: message\ndata: {}\n\n", serde_json::to_string(f).unwrap_or_default());
        if stream.write_all(line.as_bytes()).await.is_err() {
            return;
        }
    }
    let _ = stream.flush().await;
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_pairs(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(p), String::new()),
        })
        .collect()
}

fn param<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn bearer(headers: &HashMap<String, String>) -> Option<String> {
    let v = headers.get("authorization")?;
    let rest = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer "))?;
    Some(rest.trim().to_string())
}

fn is_authorized(state: &ServerState, headers: &HashMap<String, String>) -> bool {
    if !state.oauth {
        return true;
    }
    let Some(tok) = bearer(headers) else { return false };
    match state.oauth_state.access.get(&tok) {
        Some(exp) => *exp > now_unix(),
        None => false,
    }
}

fn unauthorized_response(state: &ServerState) -> (Vec<(&'static str, String)>, Value) {
    let meta = format!("{}/.well-known/oauth-protected-resource", state.origin());
    (
        vec![("WWW-Authenticate", format!("Bearer resource_metadata=\"{meta}\""))],
        json!({"error": "unauthorized", "error_description": "missing or expired bearer token"}),
    )
}

async fn handle_oauth(stream: &mut TcpStream, req: &HttpReq, state: Arc<Mutex<ServerState>>) {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/.well-known/oauth-protected-resource") => {
            let origin = state.lock().unwrap().origin();
            write_json(stream, "200 OK", &[], &json!({"resource": origin, "authorization_servers": [origin], "scopes_supported": ["mcp"]})).await;
        }
        ("GET", "/.well-known/oauth-authorization-server") => {
            let origin = state.lock().unwrap().origin();
            write_json(
                stream,
                "200 OK",
                &[],
                &json!({
                    "issuer": origin,
                    "authorization_endpoint": format!("{origin}/authorize"),
                    "token_endpoint": format!("{origin}/token"),
                    "registration_endpoint": format!("{origin}/register"),
                    "response_types_supported": ["code"],
                    "grant_types_supported": ["authorization_code", "refresh_token"],
                    "code_challenge_methods_supported": ["S256"],
                    "token_endpoint_auth_methods_supported": ["none"]
                }),
            )
            .await;
        }
        ("POST", "/register") => {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let redirects: Vec<String> = body
                .get("redirect_uris")
                .and_then(|r| r.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            if redirects.is_empty() {
                write_json(stream, "400 Bad Request", &[], &json!({"error": "invalid_client_metadata", "error_description": "redirect_uris required"})).await;
                return;
            }
            let client_id = {
                let mut st = state.lock().unwrap();
                st.oauth_state.seq += 1;
                let cid = format!("client-{}", st.oauth_state.seq);
                st.oauth_state.clients.insert(cid.clone(), redirects.clone());
                cid
            };
            write_json(stream, "201 Created", &[], &json!({"client_id": client_id, "redirect_uris": redirects, "token_endpoint_auth_method": "none"})).await;
        }
        ("GET", "/authorize") => {
            let pairs = parse_pairs(&req.query);
            let response_type = param(&pairs, "response_type").unwrap_or("").to_string();
            let client_id = param(&pairs, "client_id").unwrap_or("").to_string();
            let redirect_uri = param(&pairs, "redirect_uri").unwrap_or("").to_string();
            let state_param = param(&pairs, "state").unwrap_or("").to_string();
            let challenge = param(&pairs, "code_challenge").unwrap_or("").to_string();
            let method = param(&pairs, "code_challenge_method").unwrap_or("").to_string();
            // Lock scope: all validation + code issue happens before any await.
            let prep: Result<String, String> = {
                let mut st = state.lock().unwrap();
                if req.method != "GET" || response_type != "code" {
                    Err("response_type must be code".to_string())
                } else if state_param.is_empty() || challenge.is_empty() || method != "S256" {
                    Err("state, code_challenge and code_challenge_method=S256 are required".to_string())
                } else {
                    match st.oauth_state.clients.get(&client_id) {
                        Some(uris) if uris.iter().any(|u| u == &redirect_uri) => {
                            st.oauth_state.seq += 1;
                            let code = format!("code-{}", st.oauth_state.seq);
                            st.oauth_state.codes.insert(
                                code.clone(),
                                AuthCode { client_id: client_id.clone(), redirect_uri: redirect_uri.clone(), challenge: challenge.clone() },
                            );
                            Ok(code)
                        }
                        _ => Err("unknown client_id or unregistered redirect_uri".to_string()),
                    }
                }
            };
            match prep {
                Ok(code) => {
                    let sep = if redirect_uri.contains('?') { '&' } else { '?' };
                    let location = format!("{redirect_uri}{sep}code={code}&state={state_param}");
                    write_response(stream, "302 Found", None, &[("Location", location)], b"").await;
                }
                Err(msg) => {
                    write_json(stream, "400 Bad Request", &[], &json!({"error": "invalid_request", "error_description": msg})).await;
                }
            }
        }
        ("POST", "/token") => {
            let body = String::from_utf8_lossy(&req.body);
            let pairs = parse_pairs(body.trim());
            let grant = param(&pairs, "grant_type").unwrap_or("").to_string();
            let client_id = param(&pairs, "client_id").unwrap_or("").to_string();
            // Lock scope: all validation + token issue happens before any await.
            let outcome: Result<Value, Value> = {
                let mut st = state.lock().unwrap();
                let ttl = st.oauth_ttl;
                let now = now_unix();
                let issue = |os: &mut OAuthState, cid: &str| -> Value {
                    os.seq += 1;
                    let n = os.seq;
                    let access_token = format!("at-{n}");
                    let refresh_token = format!("rt-{n}");
                    os.access.insert(access_token.clone(), now + ttl);
                    os.refresh.insert(refresh_token.clone(), cid.to_string());
                    json!({"access_token": access_token, "token_type": "Bearer", "expires_in": ttl, "refresh_token": refresh_token})
                };
                match grant.as_str() {
                    "authorization_code" => {
                        let code = param(&pairs, "code").unwrap_or("").to_string();
                        let redirect_uri = param(&pairs, "redirect_uri").unwrap_or("");
                        let verifier = param(&pairs, "code_verifier").unwrap_or("");
                        let ok = match st.oauth_state.codes.get(&code) {
                            Some(c) => c.client_id == client_id && c.redirect_uri == redirect_uri && pkce_challenge(verifier) == c.challenge,
                            None => false,
                        };
                        if !ok {
                            Err(json!({"error": "invalid_grant", "error_description": "bad code, redirect_uri, client_id or PKCE verifier"}))
                        } else {
                            st.oauth_state.codes.remove(&code);
                            let resp = issue(&mut st.oauth_state, &client_id);
                            Ok(resp)
                        }
                    }
                    "refresh_token" => {
                        let rt = param(&pairs, "refresh_token").unwrap_or("").to_string();
                        let ok = st.oauth_state.refresh.get(&rt).map(|c| c == &client_id).unwrap_or(false);
                        if !ok {
                            Err(json!({"error": "invalid_grant", "error_description": "unknown refresh_token"}))
                        } else {
                            st.oauth_state.refresh.remove(&rt);
                            let resp = issue(&mut st.oauth_state, &client_id);
                            Ok(resp)
                        }
                    }
                    _ => Err(json!({"error": "unsupported_grant_type"})),
                }
            };
            match outcome {
                Ok(resp) => write_json(stream, "200 OK", &[], &resp).await,
                Err(resp) => write_json(stream, "400 Bad Request", &[], &resp).await,
            }
        }
        _ => {
            write_json(stream, "404 Not Found", &[], &json!({"error": "not_found"})).await;
        }
    }
}

fn sse_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn sse_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn text_result(id: &Value, text: &str) -> Value {
    sse_result(id, json!({"content": [{"type": "text", "text": text}]}))
}

async fn handle_mcp(stream: &mut TcpStream, req: &HttpReq, state: Arc<Mutex<ServerState>>) {
    let unauthorized = {
        let st = state.lock().unwrap();
        if is_authorized(&st, &req.headers) {
            None
        } else {
            Some(unauthorized_response(&st))
        }
    };
    if let Some((extra, body)) = unauthorized {
        write_json(stream, "401 Unauthorized", &extra, &body).await;
        return;
    }
    match req.method.as_str() {
        "GET" => handle_mcp_get(stream, req, state).await,
        "DELETE" => {
            let sid = req.headers.get("mcp-session-id").cloned().unwrap_or_default();
            let existed = state.lock().unwrap().sessions.remove(&sid).is_some();
            write_response(stream, if existed { "200 OK" } else { "404 Not Found" }, None, &[], b"").await;
        }
        "POST" => handle_mcp_post(stream, req, state).await,
        _ => write_json(stream, "405 Method Not Allowed", &[], &json!({"error": "method_not_allowed"})).await,
    }
}

async fn handle_mcp_get(stream: &mut TcpStream, req: &HttpReq, state: Arc<Mutex<ServerState>>) {
    let sid = req.headers.get("mcp-session-id").cloned().unwrap_or_default();
    let rx_opt = {
        let st = state.lock().unwrap();
        st.sessions.get(&sid).map(|s| s.notif_tx.subscribe())
    };
    let Some(mut rx) = rx_opt else {
        write_response(stream, "404 Not Found", Some("text/plain"), &[], b"session not found").await;
        return;
    };
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n: connected\n\n";
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.flush().await;
    loop {
        tokio::select! {
            r = rx.recv() => {
                match r {
                    Ok(()) => {
                        let frame = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\",\"params\":{}}\n\n";
                        if stream.write_all(frame.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = stream.flush().await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                // Detect client disconnect: a zero-byte peek means EOF.
                let mut probe = [0u8; 1];
                match stream.try_read(&mut probe) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
        }
    }
}

async fn handle_mcp_post(stream: &mut TcpStream, req: &HttpReq, state: Arc<Mutex<ServerState>>) {
    let Ok(msg) = serde_json::from_slice::<Value>(&req.body) else {
        write_json(stream, "400 Bad Request", &[], &json!({"error": "invalid_json"})).await;
        return;
    };
    let sid_header = req.headers.get("mcp-session-id").cloned().unwrap_or_default();
    let Some(method) = msg.get("method").and_then(|m| m.as_str()).map(|s| s.to_string()) else {
        // A response from the client (to a server→client request such as ping).
        if msg.get("id").and_then(|i| i.as_str()) == Some("srv-ping-1") {
            let answered = msg.get("result").is_some();
            let mut st = state.lock().unwrap();
            if let Some(s) = st.sessions.get_mut(&sid_header) {
                s.ping_answered = answered;
            }
        }
        write_response(stream, "202 Accepted", None, &[], b"").await;
        return;
    };
    let id = msg.get("id").cloned();
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    let Some(id) = id else {
        // Client notification (e.g. notifications/initialized).
        write_response(stream, "202 Accepted", None, &[], b"").await;
        return;
    };
    match method.as_str() {
        "initialize" => {
            let (sid, rx) = {
                let mut st = state.lock().unwrap();
                st.session_seq += 1;
                let sid = format!("sess-{}", st.session_seq);
                let (tx, _rx) = tokio::sync::broadcast::channel::<()>(8);
                st.sessions.insert(sid.clone(), HttpSession { triggered: false, ping_answered: false, notif_tx: tx });
                (sid, _rx)
            };
            drop(rx);
            let protocol = params.get("protocolVersion").cloned().unwrap_or_else(|| json!("2025-06-18"));
            let ping = json!({"jsonrpc": "2.0", "id": "srv-ping-1", "method": "ping"});
            let result = sse_result(
                &id,
                json!({
                    "protocolVersion": protocol,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fake-mcp", "version": "0.1.0"}
                }),
            );
            write_sse(stream, &[ping, result], &[("Mcp-Session-Id", sid)]).await;
        }
        _ => {
            let exists = state.lock().unwrap().sessions.contains_key(&sid_header);
            if !exists {
                write_response(stream, "404 Not Found", Some("text/plain"), &[], b"session not found").await;
                return;
            }
            match method.as_str() {
                "tools/list" => {
                    let triggered = state.lock().unwrap().sessions.get(&sid_header).map(|s| s.triggered).unwrap_or(false);
                    let result = if params.get("cursor").and_then(|c| c.as_str()) == Some("page2") {
                        sse_result(&id, json!({"tools": [big_tool()]}))
                    } else {
                        sse_result(&id, json!({"tools": page1_tools(triggered), "nextCursor": "page2"}))
                    };
                    write_sse(stream, &[result], &[]).await;
                }
                "tools/call" => {
                    let tool = params.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    // `echo` replies with plain `application/json` (exercises the
                    // non-SSE response path); everything else uses SSE.
                    let json_reply = tool == "echo";
                    let frame = match tool.as_str() {
                        "echo" => {
                            let text = args.get("text").and_then(|t| t.as_str()).unwrap_or("");
                            text_result(&id, &format!("echo: {text}"))
                        }
                        "fail" => sse_result(&id, json!({"content": [{"type": "text", "text": "boom"}], "isError": true})),
                        "slow" => {
                            let ms = args.get("ms").and_then(|m| m.as_u64()).unwrap_or(5000);
                            tokio::time::sleep(Duration::from_millis(ms)).await;
                            text_result(&id, "slow done")
                        }
                        "big" => {
                            let n = args.get("n").and_then(|m| m.as_u64()).unwrap_or(50_000) as usize;
                            text_result(&id, &"x".repeat(n))
                        }
                        "was_ping_answered" => {
                            let ping_answered = state.lock().unwrap().sessions.get(&sid_header).map(|s| s.ping_answered).unwrap_or(false);
                            text_result(&id, if ping_answered { "yes" } else { "no" })
                        }
                        "trigger_list_changed" => {
                            // Wait briefly for the GET SSE stream to be connected.
                            let tx = state.lock().unwrap().sessions.get(&sid_header).map(|s| s.notif_tx.clone());
                            let Some(tx) = tx else {
                                write_sse(stream, &[sse_error(&id, -32603, "session vanished")], &[]).await;
                                return;
                            };
                            let mut receivers = 0usize;
                            for _ in 0..50 {
                                receivers = tx.receiver_count();
                                if receivers > 0 {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                            if let Some(s) = state.lock().unwrap().sessions.get_mut(&sid_header) {
                                s.triggered = true;
                            }
                            if receivers > 0 {
                                let _ = tx.send(());
                            }
                            text_result(&id, &format!("list_changed triggered (receivers={receivers})"))
                        }
                        "drop_session" => {
                            state.lock().unwrap().sessions.remove(&sid_header);
                            text_result(&id, "dropped")
                        }
                        "late_tool" => text_result(&id, "late"),
                        "die" => std::process::exit(1),
                        other => sse_error(&id, -32602, &format!("unknown tool: {other}")),
                    };
                    if json_reply {
                        write_json(stream, "200 OK", &[], &frame).await;
                    } else {
                        write_sse(stream, &[frame], &[]).await;
                    }
                }
                other => write_sse(stream, &[sse_error(&id, -32601, &format!("method not found: {other}"))], &[]).await,
            }
        }
    }
}

async fn handle_conn(mut stream: TcpStream, state: Arc<Mutex<ServerState>>) {
    let Some(req) = read_request(&mut stream).await else { return };
    match req.path.as_str() {
        "/mcp" => handle_mcp(&mut stream, &req, state).await,
        p if p.starts_with("/.well-known/") || p == "/register" || p == "/authorize" || p == "/token" => handle_oauth(&mut stream, &req, state).await,
        _ => write_json(&mut stream, "404 Not Found", &[], &json!({"error": "not_found"})).await,
    }
}

async fn http_main(addr: String, oauth: bool, oauth_ttl: u64) {
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind fake MCP HTTP listener");
    let local = listener.local_addr().expect("local_addr").to_string();
    println!("LISTENING {local}");
    let _ = std::io::stdout().flush();
    let state =
        Arc::new(Mutex::new(ServerState { addr: local, oauth, oauth_ttl, sessions: HashMap::new(), oauth_state: OAuthState::default(), session_seq: 0 }));
    loop {
        let Ok((stream, _)) = listener.accept().await else { continue };
        let st = state.clone();
        tokio::spawn(async move {
            let _ = handle_conn(stream, st).await;
        });
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Keep the base64url helper referenced so the binary also exercises the
    // public oauth encoding helper (used by tests through /token PKCE).
    let _ = base64url(b"tea");
    if let Some(i) = args.iter().position(|a| a == "--http") {
        let addr = args.get(i + 1).cloned().unwrap_or_else(|| "127.0.0.1:0".to_string());
        let oauth = args.iter().any(|a| a == "--oauth");
        let ttl = args.iter().position(|a| a == "--oauth-ttl").and_then(|i| args.get(i + 1)).and_then(|s| s.parse::<u64>().ok()).unwrap_or(3600);
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
        rt.block_on(http_main(addr, oauth, ttl));
    } else {
        let env_tool = args.iter().any(|a| a == "--env-tool");
        let counter_file = args.iter().position(|a| a == "--counter-file").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from);
        stdio_main(env_tool, counter_file);
    }
}
