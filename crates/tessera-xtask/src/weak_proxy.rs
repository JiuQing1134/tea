//! Tiny OpenAI-compatible proxy in front of a local llama-server / Ollama endpoint for the
//! weak-model A/B. Small models emit tool calls as fenced ```json {"name":..,"arguments":..}```
//! text instead of the OpenAI `tool_calls` field; this proxy rewrites such a block into a real
//! OpenAI `tool_call` so the weak model can drive tools. Both A/B arms go through the same
//! proxy (format repair only). Pure std + serde_json (no async runtime, no web framework).

use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const UPSTREAM_HOST: &str = "127.0.0.1";
const UPSTREAM_PORT: u16 = 11434;
const UPSTREAM_PATH: &str = "/v1/chat/completions";

static CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

fn log(msg: &str) {
    let path = std::env::temp_dir().join("toolfix_proxy.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

fn new_call_id() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    let c = CALL_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut x = nanos ^ (c.wrapping_mul(0x9E37_79B9_7F4A_7C15)).rotate_left(17);
    let mut out = String::from("call_");
    for _ in 0..5 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{:08x}", x as u32));
    }
    out.truncate(5 + 20);
    out
}

// ---------------------------------------------------------------------------
// tool-call text repair
// ---------------------------------------------------------------------------

fn parse_one_json(s: &str) -> Option<(Value, usize)> {
    let mut de = serde_json::Deserializer::from_str(s).into_iter::<Value>();
    match de.next() {
        Some(Ok(v)) => Some((v, de.byte_offset())),
        _ => None,
    }
}

fn is_call_like(v: &Value) -> bool {
    match v.as_object() {
        Some(o) => o.get("name").map(|n| n.is_string()).unwrap_or(false) && (o.contains_key("arguments") || o.contains_key("parameters")),
        None => false,
    }
}

/// Find fenced code blocks: returns `(block_start, inner_start, inner_end, block_end)`.
fn fenced_blocks(content: &str) -> Vec<(usize, usize, usize, usize)> {
    let mut out = Vec::new();
    let bytes = content.as_bytes();
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"```" {
            let mut j = i + 3;
            if content[j..].starts_with("json") {
                j += 4;
            }
            // skip whitespace after the opening fence / language tag
            while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                j += 1;
            }
            // find the closing fence
            if let Some(rel) = content[j..].find("```") {
                let end = j + rel;
                let mut inner_end = end;
                while inner_end > j && (bytes[inner_end - 1] as char).is_ascii_whitespace() {
                    inner_end -= 1;
                }
                out.push((i, j, inner_end, end + 3));
                i = end + 3;
                continue;
            } else {
                break;
            }
        }
        i += 1;
    }
    out
}

fn scan_calls(text: &str, base_offset: usize, calls: &mut Vec<Value>, spans: &mut Vec<(usize, usize)>) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' || bytes[i] == b'[' {
            if let Some((v, consumed)) = parse_one_json(&text[i..]) {
                if is_call_like(&v) {
                    calls.push(v);
                    spans.push((base_offset + i, base_offset + i + consumed));
                }
                i += consumed.max(1);
                continue;
            }
        }
        i += 1;
    }
}

fn strip_tool_response_blocks(mut s: String) -> String {
    loop {
        let open = s.find("<tool_response>");
        let close = s.find("</tool_response>");
        let Some(start) = (match (open, close) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }) else {
            break;
        };
        // find the end: the next closing tag after the tag start (or the end of the string)
        let after_tag = start + 1;
        match s[after_tag..].find("</tool_response>") {
            Some(rel) => {
                let end = after_tag + rel + "</tool_response>".len();
                s.replace_range(start..end, "");
            }
            None => {
                s.truncate(start);
                break;
            }
        }
    }
    s
}

/// Returns `(calls, remaining_text)` where each call is `{"name": str, "arguments": object}`.
pub fn extract_tool_calls(content: &str) -> (Vec<Value>, String) {
    if content.is_empty() {
        return (Vec::new(), String::new());
    }
    let mut calls: Vec<Value> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (b_start, i_start, i_end, b_end) in fenced_blocks(content) {
        let inner = &content[i_start..i_end];
        let mut block_calls: Vec<Value> = Vec::new();
        let mut block_spans: Vec<(usize, usize)> = Vec::new();
        scan_calls(inner, 0, &mut block_calls, &mut block_spans);
        if !block_calls.is_empty() {
            calls.extend(block_calls);
            spans.push((b_start, b_end));
        }
    }
    if calls.is_empty() {
        scan_calls(content, 0, &mut calls, &mut spans);
    }
    if calls.is_empty() {
        return (Vec::new(), content.to_string());
    }
    let mut out: Vec<Value> = Vec::new();
    for obj in &calls {
        let name = obj.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let raw = obj.get("arguments").or_else(|| obj.get("parameters")).cloned().unwrap_or(Value::Null);
        let args = match raw {
            Value::String(s) => match serde_json::from_str::<Value>(&s) {
                Ok(Value::Object(o)) => Value::Object(o),
                Ok(other) => json!({ "input": other }),
                Err(_) => json!({ "input": s }),
            },
            Value::Object(o) => Value::Object(o),
            Value::Null => json!({}),
            other => json!({ "input": other }),
        };
        out.push(json!({ "name": name, "arguments": args }));
    }
    // remove the matched call spans (from the end so offsets stay valid)
    let mut de_duped = spans.clone();
    de_duped.sort();
    de_duped.dedup();
    let mut rest = content.to_string();
    for (st, en) in de_duped.into_iter().rev() {
        if st <= rest.len() && en <= rest.len() && st <= en {
            rest.replace_range(st..en, " ");
        }
    }
    rest = strip_tool_response_blocks(rest);
    (out, rest.trim().to_string())
}

// ---------------------------------------------------------------------------
// HTTP client / server (minimal HTTP/1.1, Connection: close)
// ---------------------------------------------------------------------------

fn read_http_head(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            return Ok((buf[..pos + 4].to_vec(), buf[pos + 4..].to_vec()));
        }
        if buf.len() > 1024 * 1024 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "header too large"));
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof before header end"));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = find_subslice(data, b"\r\n") else { break };
        let line = String::from_utf8_lossy(&data[..pos]);
        let size_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            out.extend_from_slice(data);
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

fn upstream_post(body: &str) -> Result<Value, String> {
    let mut stream = TcpStream::connect((UPSTREAM_HOST, UPSTREAM_PORT)).map_err(|e| format!("connect upstream: {e}"))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(600)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(60)));
    let req = format!(
        "POST {UPSTREAM_PATH} HTTP/1.1\r\nHost: {UPSTREAM_HOST}:{UPSTREAM_PORT}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).map_err(|e| format!("write upstream: {e}"))?;
    stream.flush().ok();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| format!("read upstream: {e}"))?;
    let Some(hdr_end) = find_subslice(&raw, b"\r\n\r\n") else {
        return Err("upstream: malformed HTTP response".into());
    };
    let head = String::from_utf8_lossy(&raw[..hdr_end]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let code: u16 = status_line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if k == "content-length" {
                content_length = v.parse().ok();
            }
        }
    }
    let body_bytes = &raw[hdr_end + 4..];
    let body_out: Vec<u8> = if chunked {
        decode_chunked(body_bytes)
    } else if let Some(n) = content_length {
        body_bytes[..n.min(body_bytes.len())].to_vec()
    } else {
        body_bytes.to_vec()
    };
    let text = String::from_utf8_lossy(&body_out).to_string();
    if !(200..300).contains(&code) {
        return Err(format!("HTTP {code}: {}", text.chars().take(200).collect::<String>()));
    }
    serde_json::from_str::<Value>(&text).map_err(|e| format!("upstream JSON: {e}: {}", text.chars().take(200).collect::<String>()))
}

fn respond(stream: &mut TcpStream, code: u16, ctype: &str, body: &str) {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn handle_client(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
    let (head, mut leftover) = match read_http_head(&mut stream) {
        Ok(v) => v,
        Err(_) => return,
    };
    let head_text = String::from_utf8_lossy(&head).to_string();
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/").to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    if method != "POST" {
        return respond(&mut stream, 405, "application/json", &json!({"error": "method not allowed"}).to_string());
    }
    if !path.trim_end_matches('/').ends_with("/chat/completions") {
        return respond(&mut stream, 404, "application/json", &json!({"error": "not found"}).to_string());
    }
    while leftover.len() < content_length {
        let mut tmp = [0u8; 8192];
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => leftover.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
    }
    let body_text = String::from_utf8_lossy(&leftover[..content_length.min(leftover.len())]).to_string();
    let mut body: Value = serde_json::from_str(if body_text.trim().is_empty() { "{}" } else { &body_text }).unwrap_or_else(|_| json!({}));
    let want_stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    if let Some(o) = body.as_object_mut() {
        o.insert("stream".into(), Value::Bool(false));
        o.remove("stream_options");
        if !o.contains_key("max_tokens") {
            o.insert("max_tokens".into(), json!(256));
        }
    }
    let resp = match upstream_post(&body.to_string()) {
        Ok(v) => v,
        Err(e) => return respond(&mut stream, 500, "application/json", &json!({"error": {"message": format!("upstream: {e}")}}).to_string()),
    };
    let msg = resp.pointer("/choices/0/message").cloned().unwrap_or_else(|| json!({}));
    let mut content: String = msg.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut calls: Vec<Value> = msg.get("tool_calls").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if calls.is_empty() {
        let (tcs, rest) = extract_tool_calls(&content);
        if !tcs.is_empty() {
            calls = tcs
                .iter()
                .map(|tc| {
                    let name = tc.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let args = tc.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    let summary: String = args.to_string().chars().take(80).collect();
                    log(&format!("rewrote tool call(s): {name} {summary}"));
                    json!({
                        "id": new_call_id(),
                        "type": "function",
                        "function": { "name": name, "arguments": args.to_string() }
                    })
                })
                .collect();
            content = rest;
        } else if !content.trim().is_empty() {
            let preview: String = content.trim().chars().take(120).collect();
            log(&format!("text reply ({} chars): {:?}", content.len(), preview));
        }
    }
    let finish = if !calls.is_empty() {
        "tool_calls".to_string()
    } else {
        resp.pointer("/choices/0/finish_reason").and_then(|v| v.as_str()).unwrap_or("stop").to_string()
    };
    let usage = resp.get("usage").cloned().unwrap_or_else(|| json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}));
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("weak").to_string();

    if !want_stream {
        let mut message = Map::new();
        message.insert("role".into(), json!("assistant"));
        message.insert("content".into(), if content.is_empty() { Value::Null } else { json!(content) });
        if !calls.is_empty() {
            message.insert("tool_calls".into(), json!(calls));
        }
        let out = json!({
            "id": "chatcmpl-proxy",
            "object": "chat.completion",
            "model": model,
            "choices": [{"index": 0, "message": Value::Object(message), "finish_reason": finish}],
            "usage": usage
        });
        return respond(&mut stream, 200, "application/json", &out.to_string());
    }

    let mut delta = Map::new();
    delta.insert("role".into(), json!("assistant"));
    delta.insert(
        "content".into(),
        if !content.is_empty() {
            json!(content)
        } else if calls.is_empty() {
            json!("")
        } else {
            Value::Null
        },
    );
    if !calls.is_empty() {
        let tcs: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, c)| {
                json!({
                    "index": i,
                    "id": c.get("id").cloned().unwrap_or(Value::Null),
                    "type": "function",
                    "function": c.get("function").cloned().unwrap_or(Value::Null)
                })
            })
            .collect();
        delta.insert("tool_calls".into(), json!(tcs));
    }
    let cached = usage.pointer("/prompt_tokens_details/cached_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let chunks = [
        json!({"id": "chatcmpl-proxy", "object": "chat.completion.chunk", "model": model,
               "choices": [{"index": 0, "delta": Value::Object(delta), "finish_reason": Value::Null}]}),
        json!({"id": "chatcmpl-proxy", "object": "chat.completion.chunk", "model": model,
               "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}),
        json!({"id": "chatcmpl-proxy", "object": "chat.completion.chunk", "model": model,
               "choices": [],
               "usage": {
                   "prompt_tokens": usage.get("prompt_tokens").cloned().unwrap_or(json!(0)),
                   "completion_tokens": usage.get("completion_tokens").cloned().unwrap_or(json!(0)),
                   "total_tokens": usage.get("total_tokens").cloned().unwrap_or(json!(0)),
                   "prompt_cache_hit_tokens": cached
               }}),
    ];
    let mut sse = String::new();
    for c in &chunks {
        sse.push_str("data: ");
        sse.push_str(&c.to_string());
        sse.push_str("\n\n");
    }
    sse.push_str("data: [DONE]\n\n");
    respond(&mut stream, 200, "text/event-stream", &sse);
}

pub fn run(port: u16) {
    let addr = format!("127.0.0.1:{port}");
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("weak-proxy: cannot bind {addr}: {e}");
            return;
        }
    };
    log("=== proxy start ===");
    println!("tessera weak-proxy listening on http://{addr} (upstream http://{UPSTREAM_HOST}:{UPSTREAM_PORT}{UPSTREAM_PATH})");
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                std::thread::spawn(move || handle_client(s));
            }
            Err(_) => continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_fenced_json_tool_call_and_strips_block() {
        let content = "Let me check.\n```json\n{\"name\": \"read\", \"arguments\": {\"path\": \"a.rs\"}}\n```\nDone.";
        let (calls, rest) = extract_tool_calls(content);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["name"], "read");
        assert_eq!(calls[0]["arguments"]["path"], "a.rs");
        assert!(!rest.contains("```"));
        assert!(rest.contains("Let me check."));
    }

    #[test]
    fn rewrites_raw_json_and_string_arguments() {
        let content = "{\"name\":\"grep\",\"parameters\":\"{\\\"q\\\":\\\"x\\\"}\"} trailing";
        let (calls, rest) = extract_tool_calls(content);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["arguments"]["q"], "x");
        assert_eq!(rest, "trailing");
    }

    #[test]
    fn plain_text_is_returned_unchanged_and_tool_response_blocks_are_stripped_after_a_rewrite() {
        // Like the original Python proxy: content without any tool-call JSON is returned verbatim.
        let content = "answer <tool_response>ignored</tool_response> tail";
        let (calls, rest) = extract_tool_calls(content);
        assert!(calls.is_empty());
        assert_eq!(rest, content);
        assert_eq!(strip_tool_response_blocks(content.to_string()), "answer  tail");
        // After a rewrite the tool_response blocks are stripped from the remaining text.
        let mixed = "{\"name\":\"read\",\"arguments\":{}}<tool_response>x</tool_response> done";
        let (calls2, rest2) = extract_tool_calls(mixed);
        assert_eq!(calls2.len(), 1);
        assert_eq!(rest2.trim(), "done");
        let (calls3, rest3) = extract_tool_calls("just text");
        assert!(calls3.is_empty());
        assert_eq!(rest3, "just text");
    }

    #[test]
    fn chunked_decoder_handles_two_chunks() {
        let raw = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(String::from_utf8(decode_chunked(raw)).unwrap(), "Wikipedia");
    }
}
