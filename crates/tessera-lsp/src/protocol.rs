use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// `file://` URI reported by the language server.
    pub uri: String,
    /// 0-based line (LSP native); UI converts to 1-based when displaying.
    pub line: u32,
    /// 0-based UTF-16 column (LSP native).
    pub character: u32,
    /// 1=Error, 2=Warning, 3=Information, 4=Hint.
    pub severity: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Encode a JSON-RPC message with LSP `Content-Length` framing.
pub fn encode_message(value: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut out = Vec::with_capacity(body.len() + 32);
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(&body);
    out
}

/// Read one framed message. Returns `Ok(None)` on clean EOF.
pub async fn read_message<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing Content-Length header",
            ));
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_length = rest.trim().parse::<usize>().ok();
        }
        // Other headers (Content-Type, ...) are ignored.
    }
    let len = content_length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length"))?;
    if len > 64 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "LSP message too large"));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let v: Value = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad LSP JSON: {e}")))?;
    Ok(Some(v))
}

/// Convert a filesystem path to a `file://` URI.
///
/// Windows notes: `canonicalize` returns a `\\?\` verbatim path; the prefix is
/// stripped so the URI is the standard `file:///C:/dir/file.rs` form. Any byte
/// outside the URI path-safe set (space, `%`, `#`, non-ASCII UTF-8, ...) is
/// percent-encoded, and decoded back by [`uri_to_path`].
pub fn path_to_uri(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut s = abs.to_string_lossy().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    let s = if s.starts_with('/') { s } else { format!("/{s}") };
    let mut out = String::from("file://");
    for b in s.bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':' | b'@' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b'!');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decode `%XX` sequences in a URI path into bytes (UTF-8).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Convert a `file://` URI back to a filesystem path (inverse of [`path_to_uri`]).
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = percent_decode(rest);
    // `/C:/dir/file.rs` -> `C:/dir/file.rs` on Windows.
    let trimmed = if cfg!(windows) {
        let b = decoded.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            decoded[1..].to_string()
        } else {
            decoded
        }
    } else {
        decoded
    };
    Some(PathBuf::from(trimmed))
}

/// Convert a single raw LSP diagnostic JSON object into our `Diagnostic`.
pub fn diagnostic_from_raw(uri: &str, raw: &Value) -> Option<Diagnostic> {
    let message = raw.get("message")?.as_str()?.to_string();
    let line = raw
        .get("range")
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("line"))
        .and_then(|l| l.as_u64())
        .unwrap_or(0) as u32;
    let character = raw
        .get("range")
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("character"))
        .and_then(|c| c.as_u64())
        .unwrap_or(0) as u32;
    let severity = raw.get("severity").and_then(|s| s.as_u64()).unwrap_or(1) as u8;
    let code = raw.get("code").map(|c| match c {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    });
    let source = raw.get("source").and_then(|s| s.as_str()).map(str::to_string);
    Some(Diagnostic { uri: uri.to_string(), line, character, severity, code, message, source })
}

/// Parse `textDocument/publishDiagnostics` params into a flat diagnostic list.
pub fn parse_publish_diagnostics(params: &Value) -> Vec<Diagnostic> {
    let uri = params.get("uri").and_then(|u| u.as_str()).unwrap_or("");
    params
        .get("diagnostics")
        .and_then(|d| d.as_array())
        .map(|arr| arr.iter().filter_map(|raw| diagnostic_from_raw(uri, raw)).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[test]
    fn encode_decode_roundtrip() {
        let msg = serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"ok":true}});
        let bytes = encode_message(&msg);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("Content-Length: "));
        assert!(text.contains("\r\n\r\n"));
    }

    #[tokio::test]
    async fn reads_framed_messages_including_extra_headers() {
        let msg = serde_json::json!({"jsonrpc":"2.0","method":"m","params":{}});
        let body = serde_json::to_vec(&msg).unwrap();
        let mut wire = format!(
            "Content-Length: {}\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n",
            body.len()
        )
        .into_bytes();
        wire.extend_from_slice(&body);
        let mut reader = BufReader::new(std::io::Cursor::new(wire));
        let got = read_message(&mut reader).await.unwrap().unwrap();
        assert_eq!(got, msg);
        assert!(read_message(&mut reader).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rejects_missing_content_length() {
        let wire = b"X-Test: 1\r\n\r\n{}".to_vec();
        let mut reader = BufReader::new(std::io::Cursor::new(wire));
        let err = read_message(&mut reader).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn parses_publish_diagnostics() {
        let params = serde_json::json!({
            "uri": "file:///work/src/main.rs",
            "diagnostics": [
                {"range":{"start":{"line":4,"character":2},"end":{"line":4,"character":8}},"severity":1,"code":"E0308","source":"rustc","message":"mismatched types"},
                {"range":{"start":{"line":9,"character":0},"end":{"line":9,"character":1}},"severity":2,"message":"unused variable"}
            ]
        });
        let diags = parse_publish_diagnostics(&params);
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].line, 4);
        assert_eq!(diags[0].severity, 1);
        assert_eq!(diags[0].code.as_deref(), Some("E0308"));
        assert_eq!(diags[1].severity, 2);
        assert!(diags[1].code.is_none());
    }

    #[test]
    fn uri_conversion_basic() {
        let uri = path_to_uri(Path::new("C:/a b/c.rs"));
        assert!(uri.starts_with("file:///"), "{uri}");
        assert!(uri.contains("%20"), "{uri}");
    }

    #[test]
    fn uri_roundtrip_for_existing_file_with_unicode_and_spaces() {
        let dir = std::env::temp_dir().join(format!("tessera lsp 测试 {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b#c.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let uri = path_to_uri(&file);
        assert!(uri.starts_with("file:///"), "{uri}");
        assert!(!uri.contains("//?/"), "verbatim prefix must be stripped: {uri}");
        assert!(!uri.contains(' '), "space must be encoded: {uri}");
        assert!(!uri.contains('#'), "hash must be encoded: {uri}");
        let back = uri_to_path(&uri).unwrap();
        assert_eq!(
            std::fs::canonicalize(&back).unwrap(),
            std::fs::canonicalize(&file).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uri_to_path_handles_encoded_drive_and_escapes() {
        let p = uri_to_path("file:///C%3A/work/a%20b/c.rs").unwrap();
        let s = p.to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            assert_eq!(s, "C:/work/a b/c.rs");
        } else {
            assert!(s.ends_with("/C:/work/a b/c.rs"), "{s}");
        }
        assert!(uri_to_path("https://example.com/x").is_none());
    }
}
