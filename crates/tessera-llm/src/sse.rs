use serde_json::Value;

/// Minimal incremental SSE frame splitter.
/// Feed text chunks; returns `(event_name, data)` pairs when a blank line ends a frame.
pub struct SseReader {
    buf: String,
    event_name: String,
    data_lines: Vec<String>,
}

impl Default for SseReader {
    fn default() -> Self {
        Self::new()
    }
}

impl SseReader {
    pub fn new() -> Self {
        Self { buf: String::new(), event_name: String::new(), data_lines: Vec::new() }
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<(String, String)> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_string();
            self.buf.drain(..pos + 1);
            if line.is_empty() {
                if !self.event_name.is_empty() || !self.data_lines.is_empty() {
                    out.push((std::mem::take(&mut self.event_name), self.data_lines.join("\n")));
                    self.data_lines.clear();
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("event:") {
                self.event_name = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("data:") {
                self.data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
            // comments (":") and id:/retry: are ignored
        }
        out
    }

    /// Flush a trailing frame that was not terminated by a blank line.
    pub fn flush(&mut self) -> Option<(String, String)> {
        if self.event_name.is_empty() && self.data_lines.is_empty() {
            return None;
        }
        Some((std::mem::take(&mut self.event_name), std::mem::take(&mut self.data_lines).join("\n")))
    }
}

/// Key inserted into tool arguments when a provider streamed malformed or
/// truncated JSON. The kernel recognizes this marker and fails the call closed
/// without dispatching it.
pub const INVALID_TOOL_ARGUMENTS_KEY: &str = "_tessera_protocol_error";

/// Parse a completed tool-call argument payload strictly.
///
/// We deliberately do **not** "close" truncated JSON: guessing the missing tail
/// can turn a partial shell command or file write into an unintended real side
/// effect. A valid empty payload is interpreted as `{}`; every other non-object
/// or malformed payload becomes a marked error object that cannot execute.
pub fn strict_tool_arguments(input: &str) -> Value {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return serde_json::json!({});
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v @ Value::Object(_)) => v,
        Ok(_) => serde_json::json!({
            INVALID_TOOL_ARGUMENTS_KEY: "tool arguments must be a JSON object"
        }),
        Err(e) => serde_json::json!({
            INVALID_TOOL_ARGUMENTS_KEY: format!("malformed or truncated tool arguments: {e}")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_frames() {
        let mut r = SseReader::new();
        let frames = r.feed("event: content_block_delta\ndata: {\"a\":1}\n\ndata: [DONE]\n\n");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].0, "content_block_delta");
        assert_eq!(frames[0].1, "{\"a\":1}");
        assert_eq!(frames[1].1, "[DONE]");
    }

    #[test]
    fn sse_split_chunks() {
        let mut r = SseReader::new();
        assert!(r.feed("data: {\"x\"").is_empty());
        let frames = r.feed(":2}\n\n");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, "{\"x\":2}");
    }

    #[test]
    fn truncated_tool_json_is_marked_not_repaired() {
        let v = strict_tool_arguments("{\"path\": \"a.txt\"");
        assert!(v[INVALID_TOOL_ARGUMENTS_KEY].as_str().is_some());
        assert!(v.get("path").is_none(), "must not execute guessed fields: {v}");
        let v = strict_tool_arguments("{\"edits\": [{\"old\": \"a\"");
        assert!(v[INVALID_TOOL_ARGUMENTS_KEY].as_str().is_some());
        assert!(v.get("edits").is_none(), "must not expose partially parsed edits: {v}");
        assert_eq!(strict_tool_arguments("{\"a\": 1}")["a"], 1);
        assert_eq!(strict_tool_arguments("  "), serde_json::json!({}));
        assert!(strict_tool_arguments("[1,2]")[INVALID_TOOL_ARGUMENTS_KEY].as_str().is_some());
    }
}
