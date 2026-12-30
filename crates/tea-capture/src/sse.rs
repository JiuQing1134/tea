//! Minimal Server-Sent Events parser.
//!
//! Lines are terminated by `\n`, `\r\n`, or `\r` at EOF; comments (`: ...`),
//! `id:`, and `retry:` fields are ignored. Multiple `data:` lines in one event
//! are joined with `\n`. Parsing stops at a `[DONE]` sentinel.

/// A single dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// Value of the `event:` field, when present.
    pub event: Option<String>,
    /// Joined `data:` lines (without the `data:` prefix).
    pub data: String,
}

/// Parse a complete SSE body into events.
///
/// A trailing event without a final blank line is flushed, which keeps
/// summaries useful for streams cut short by a client disconnect.
pub fn parse_sse(input: &str) -> Vec<SseEvent> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut out = Vec::new();
    let mut event: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    let mut saw_data = false;

    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            if saw_data {
                let data = data_lines.join("\n");
                if data.trim() == "[DONE]" {
                    break;
                }
                out.push(SseEvent { event: event.take(), data });
            }
            event = None;
            data_lines.clear();
            saw_data = false;
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => event = Some(value.trim().to_string()),
            "data" => {
                data_lines.push(value);
                saw_data = true;
            }
            _ => {}
        }
    }

    if saw_data {
        let data = data_lines.join("\n");
        if data.trim() != "[DONE]" {
            out.push(SseEvent { event, data });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_events_and_multiline_data() {
        let body = "event: message_start\ndata: {\"a\":1}\n\n: keep-alive\n\nevent: custom\ndata: line one\ndata: line two\n\n";
        let events = parse_sse(body);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("message_start"));
        assert_eq!(events[0].data, "{\"a\":1}");
        assert_eq!(events[1].event.as_deref(), Some("custom"));
        assert_eq!(events[1].data, "line one\nline two");
    }

    #[test]
    fn stops_at_done_and_handles_crlf_and_trailing_frame() {
        let body = "data: {\"n\":1}\r\n\r\ndata: [DONE]\r\n\r\ndata: {\"n\":2}\r\n\r\n";
        let events = parse_sse(body);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"n\":1}");

        let trailing = parse_sse("event: ping\ndata: {\"n\":3}");
        assert_eq!(trailing.len(), 1);
        assert_eq!(trailing[0].event.as_deref(), Some("ping"));
        assert_eq!(trailing[0].data, "{\"n\":3}");
    }

    #[test]
    fn ignores_data_without_colon_space_and_event_only_frames() {
        let events = parse_sse("event: empty\n\ndata:{\"x\":1}\n\n");
        assert_eq!(events.len(), 1);
        assert!(events[0].event.is_none());
        assert_eq!(events[0].data, "{\"x\":1}");
    }
}
