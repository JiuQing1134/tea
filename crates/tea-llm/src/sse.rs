use serde_json::Value;

/// Minimal incremental SSE frame splitter.
/// Feed text chunks; returns `(event_name, data)` pairs when a blank line ends a frame.
pub struct SseReader {
    buf: String,
    /// Byte offset of the first unprocessed byte in `buf`. Consumed prefix is
    /// drained ONCE per `feed` call instead of once per line (O(n²) -> O(n)).
    pos: usize,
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
        Self { buf: String::new(), pos: 0, event_name: String::new(), data_lines: Vec::new() }
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<(String, String)> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(rel) = self.buf[self.pos..].find('\n') {
            let pos = self.pos + rel;
            let line = self.buf[self.pos..pos].trim_end_matches('\r');
            self.pos = pos + 1;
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
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        out
    }

    /// Flush a trailing frame that was not terminated by a blank line.
    pub fn flush(&mut self) -> Option<(String, String)> {
        // Include an unterminated final `data:`/`event:` line still in `buf`.
        if self.pos < self.buf.len() {
            let tail = self.buf[self.pos..].trim_end_matches('\r');
            if let Some(rest) = tail.strip_prefix("event:") {
                self.event_name = rest.trim().to_string();
            } else if let Some(rest) = tail.strip_prefix("data:") {
                self.data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
            self.buf.clear();
            self.pos = 0;
        }
        if self.event_name.is_empty() && self.data_lines.is_empty() {
            return None;
        }
        Some((std::mem::take(&mut self.event_name), std::mem::take(&mut self.data_lines).join("\n")))
    }
}

/// Key inserted into tool arguments when a provider streamed malformed or
/// truncated JSON. The kernel recognizes this marker and fails the call closed
/// without dispatching it.
pub const INVALID_TOOL_ARGUMENTS_KEY: &str = "_tea_protocol_error";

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
    fn large_coalesced_chunk_and_unterminated_tail_are_exact() {
        let mut input = String::new();
        for i in 0..2_000 {
            input.push_str(&format!("data: {{\"i\":{i}}}\n\n"));
        }
        let mut r = SseReader::new();
        let frames = r.feed(&input);
        assert_eq!(frames.len(), 2_000);
        assert_eq!(frames[1999].1, "{\"i\":1999}");

        let mut tail_reader = SseReader::new();
        assert!(tail_reader.feed("data: {\"tail\":1}").is_empty());
        assert_eq!(tail_reader.flush(), Some((String::new(), "{\"tail\":1}".to_string())));
        assert!(tail_reader.flush().is_none(), "flush is idempotent after draining state");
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
