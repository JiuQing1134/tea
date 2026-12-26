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
        loop {
            let Some(pos) = self.buf.find('\n') else { break };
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
        Some((std::mem::take(&mut self.event_name), self.data_lines.drain(..).collect::<Vec<_>>().join("\n")))
    }
}

/// Best-effort repair for truncated tool-call JSON (§16.3 / reasonix closeTruncatedJSON).
pub fn close_truncated_json(input: &str) -> Option<Value> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    // Try progressively shorter prefixes with closed strings/brackets.
    let chars: Vec<char> = trimmed.chars().collect();
    let min_len = chars.len().saturating_sub(64);
    for cut in (min_len..=chars.len()).rev() {
        let prefix: String = chars[..cut].iter().collect();
        let closed = close_prefix(&prefix);
        if let Ok(v) = serde_json::from_str::<Value>(&closed) {
            return Some(v);
        }
    }
    None
}

fn close_prefix(prefix: &str) -> String {
    let mut in_str = false;
    let mut escape = false;
    let mut stack: Vec<char> = Vec::new();
    for c in prefix.chars() {
        if in_str {
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
        } else {
            match c {
                '"' => in_str = true,
                '{' => stack.push('}'),
                '[' => stack.push(']'),
                '}' | ']' => {
                    stack.pop();
                }
                _ => {}
            }
        }
    }
    let mut out = prefix.trim_end().to_string();
    // drop dangling separators that cannot terminate a value
    while matches!(out.chars().last(), Some(',') | Some(':')) {
        out.pop();
        out = out.trim_end().to_string();
    }
    if in_str {
        // drop a dangling escape before closing the string
        if out.ends_with('\\') {
            out.pop();
        }
        out.push('"');
    }
    for c in stack.iter().rev() {
        out.push(*c);
    }
    out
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
    fn repair_truncated() {
        let v = close_truncated_json("{\"path\": \"a.txt\"").unwrap();
        assert_eq!(v["path"], "a.txt");
        let v = close_truncated_json("{\"edits\": [{\"old\": \"a\"").unwrap();
        assert_eq!(v["edits"][0]["old"], "a");
        assert_eq!(close_truncated_json("{\"a\": 1}").unwrap()["a"], 1);
        assert!(close_truncated_json("not json at all").is_none());
    }
}
