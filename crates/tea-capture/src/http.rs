//! Hand-written HTTP/1.1 request parsing and small response helpers.
//!
//! One request per connection (`Connection: close`). Request bodies support
//! `Content-Length`, `Transfer-Encoding: chunked`, and `Expect: 100-continue`.

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub(crate) const MAX_HEADER_BYTES: usize = 64 * 1024;
pub(crate) const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024 * 1024;
const MAX_CHUNK_LINE_BYTES: usize = 8 * 1024;

#[derive(Debug)]
pub(crate) struct IncomingRequest {
    pub method: String,
    /// Original request target, e.g. `/a/7f3c9d/v1/messages?beta=true`.
    pub target: String,
    /// Header names and trimmed values in wire order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum RequestError {
    /// The peer closed before sending any request bytes.
    Closed,
    BadRequest(&'static str),
    TooLarge(&'static str),
    Io(std::io::Error),
}

enum BodyFraming {
    Empty,
    Length(usize),
    Chunked,
}

struct ParsedHead {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    expect_continue: bool,
    framing: BodyFraming,
}

/// Read one complete HTTP request from `stream`.
///
/// The stream is only borrowed for the duration of the call, so the caller can
/// still write an error response when parsing fails.
pub(crate) async fn read_request(stream: &mut TcpStream) -> Result<IncomingRequest, RequestError> {
    let mut reader = BufReader::new(stream);
    let head = read_head(&mut reader).await?;
    let parsed = parse_head(&head)?;
    if parsed.expect_continue {
        let inner = reader.get_mut();
        inner.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.map_err(RequestError::Io)?;
        inner.flush().await.map_err(RequestError::Io)?;
    }
    let body = match parsed.framing {
        BodyFraming::Empty => Vec::new(),
        BodyFraming::Length(length) => read_length_body(&mut reader, length).await?,
        BodyFraming::Chunked => read_chunked_body(&mut reader).await?,
    };
    Ok(IncomingRequest { method: parsed.method, target: parsed.target, headers: parsed.headers, body })
}

async fn read_head(reader: &mut BufReader<&mut TcpStream>) -> Result<Vec<u8>, RequestError> {
    let mut head = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(RequestError::Io)?;
        if available.is_empty() {
            return Err(if head.is_empty() { RequestError::Closed } else { RequestError::BadRequest("incomplete request headers") });
        }
        let tail_len = head.len().min(3);
        let mut probe = Vec::with_capacity(tail_len + available.len());
        probe.extend_from_slice(&head[head.len() - tail_len..]);
        probe.extend_from_slice(available);
        if let Some(position) = find_bytes(&probe, b"\r\n\r\n") {
            let take_from_available = (position + 4).saturating_sub(tail_len).min(available.len());
            if head.len() + take_from_available > MAX_HEADER_BYTES {
                return Err(RequestError::BadRequest("request headers too large"));
            }
            head.extend_from_slice(&available[..take_from_available]);
            reader.consume(take_from_available);
            return Ok(head);
        }
        if head.len() + available.len() > MAX_HEADER_BYTES {
            return Err(RequestError::BadRequest("request headers too large"));
        }
        let take = available.len();
        head.extend_from_slice(available);
        reader.consume(take);
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
        })
}

fn valid_header_value(value: &str) -> bool {
    value.bytes().all(|byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7f))
}

fn parse_head(head: &[u8]) -> Result<ParsedHead, RequestError> {
    let Some(body) = head.strip_suffix(b"\r\n\r\n") else {
        return Err(RequestError::BadRequest("malformed request headers"));
    };
    let text = std::str::from_utf8(body).map_err(|_| RequestError::BadRequest("request headers are not valid UTF-8"))?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(RequestError::BadRequest("missing request line"))?;
    let mut parts = request_line.split_ascii_whitespace();
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(RequestError::BadRequest("malformed request line"));
    };
    if !is_token(method) {
        return Err(RequestError::BadRequest("invalid request method"));
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(RequestError::BadRequest("unsupported HTTP version"));
    }
    if !target.starts_with('/') || target.bytes().any(|byte| byte <= 0x20 || byte == 0x7f || byte == b'#') {
        return Err(RequestError::BadRequest("invalid request target"));
    }

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            return Err(RequestError::BadRequest("unexpected blank header line"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(RequestError::BadRequest("malformed header line"));
        };
        let name = name.trim_matches([' ', '\t']);
        if !is_token(name) {
            return Err(RequestError::BadRequest("invalid header name"));
        }
        let value = value.trim_matches([' ', '\t']);
        if !valid_header_value(value) {
            return Err(RequestError::BadRequest("invalid header value"));
        }
        headers.push((name.to_string(), value.to_string()));
    }

    let mut content_length: Option<u64> = None;
    let mut transfer_codings: Vec<String> = Vec::new();
    let mut saw_transfer_encoding = false;
    let mut expect_continue = false;
    for (name, value) in &headers {
        if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(RequestError::BadRequest("invalid content-length"));
            }
            let parsed: u64 = value.parse().map_err(|_| RequestError::BadRequest("invalid content-length"))?;
            if let Some(previous) = content_length {
                if previous != parsed {
                    return Err(RequestError::BadRequest("conflicting content-length"));
                }
            }
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            saw_transfer_encoding = true;
            for token in value.split(',') {
                let token = token.trim();
                if !token.is_empty() {
                    transfer_codings.push(token.to_ascii_lowercase());
                }
            }
        } else if name.eq_ignore_ascii_case("expect") && value.split(',').any(|token| token.trim().eq_ignore_ascii_case("100-continue")) {
            expect_continue = true;
        }
    }

    let framing = if saw_transfer_encoding {
        if content_length.is_some() {
            return Err(RequestError::BadRequest("both transfer-encoding and content-length present"));
        }
        if transfer_codings.len() != 1 || transfer_codings[0] != "chunked" {
            return Err(RequestError::BadRequest("unsupported transfer-encoding"));
        }
        BodyFraming::Chunked
    } else if let Some(length) = content_length {
        let max = u64::try_from(MAX_REQUEST_BODY_BYTES).unwrap_or(u64::MAX);
        if length > max {
            return Err(RequestError::TooLarge("request body too large"));
        }
        if length == 0 {
            BodyFraming::Empty
        } else {
            let length = usize::try_from(length).map_err(|_| RequestError::TooLarge("request body too large"))?;
            BodyFraming::Length(length)
        }
    } else {
        BodyFraming::Empty
    };

    Ok(ParsedHead { method: method.to_string(), target: target.to_string(), headers, expect_continue, framing })
}

async fn read_length_body(reader: &mut BufReader<&mut TcpStream>, length: usize) -> Result<Vec<u8>, RequestError> {
    let mut body = Vec::with_capacity(length.min(64 * 1024));
    let read = (&mut *reader).take(length as u64).read_to_end(&mut body).await.map_err(RequestError::Io)?;
    if read != length {
        return Err(RequestError::BadRequest("request body shorter than content-length"));
    }
    Ok(body)
}

async fn read_chunked_body(reader: &mut BufReader<&mut TcpStream>) -> Result<Vec<u8>, RequestError> {
    let mut body = Vec::new();
    loop {
        let line = read_chunk_line(reader).await?;
        let size_part = line.split(|&byte| byte == b';').next().unwrap_or(&[]);
        let size_text = std::str::from_utf8(size_part).map_err(|_| RequestError::BadRequest("invalid chunk size"))?.trim();
        if size_text.is_empty() || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(RequestError::BadRequest("invalid chunk size"));
        }
        let size = usize::from_str_radix(size_text, 16).map_err(|_| RequestError::BadRequest("invalid chunk size"))?;
        if size == 0 {
            let mut trailer_bytes = 0usize;
            loop {
                let trailer = read_chunk_line(reader).await?;
                if trailer.is_empty() {
                    break;
                }
                trailer_bytes = trailer_bytes.saturating_add(trailer.len() + 2);
                if trailer_bytes > MAX_HEADER_BYTES {
                    return Err(RequestError::BadRequest("chunk trailers too large"));
                }
            }
            break;
        }
        if size > MAX_REQUEST_BODY_BYTES - body.len() {
            return Err(RequestError::TooLarge("request body too large"));
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..]).await.map_err(|err| map_exact_error(err, "truncated request body"))?;
        let mut terminator = [0u8; 2];
        reader.read_exact(&mut terminator).await.map_err(|err| map_exact_error(err, "truncated chunked body"))?;
        if terminator != *b"\r\n" {
            return Err(RequestError::BadRequest("malformed chunk terminator"));
        }
    }
    Ok(body)
}

/// Read a CRLF-terminated chunk-size or trailer line (delimiter stripped).
async fn read_chunk_line(reader: &mut BufReader<&mut TcpStream>) -> Result<Vec<u8>, RequestError> {
    let mut line = Vec::new();
    loop {
        let (consumed, done) = {
            let available = reader.fill_buf().await.map_err(RequestError::Io)?;
            if available.is_empty() {
                return Err(RequestError::BadRequest("unexpected end of chunked body"));
            }
            if let Some(position) = available.iter().position(|&byte| byte == b'\n') {
                if line.len() + position + 1 > MAX_CHUNK_LINE_BYTES {
                    return Err(RequestError::BadRequest("chunk line too long"));
                }
                line.extend_from_slice(&available[..=position]);
                (position + 1, true)
            } else {
                if line.len() + available.len() > MAX_CHUNK_LINE_BYTES {
                    return Err(RequestError::BadRequest("chunk line too long"));
                }
                line.extend_from_slice(available);
                (available.len(), false)
            }
        };
        reader.consume(consumed);
        if done {
            break;
        }
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(line)
}

fn map_exact_error(err: std::io::Error, message: &'static str) -> RequestError {
    if err.kind() == std::io::ErrorKind::UnexpectedEof {
        RequestError::BadRequest(message)
    } else {
        RequestError::Io(err)
    }
}

/// Write a small JSON error response and close the connection.
pub(crate) async fn write_error_response(stream: &mut TcpStream, status: u16, message: &str) -> std::io::Result<()> {
    let reason = reqwest::StatusCode::from_u16(status).ok().and_then(|code| code.canonical_reason()).unwrap_or("");
    let body = serde_json::json!({ "error": message }).to_string();
    let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.flush().await
}
