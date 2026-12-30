//! Event-log reading helpers. JSONL lines are parsed with
//! `serde_json::from_str::<tea_protocol::Event>` — exactly the shape
//! `EventLog` writes — and malformed or torn lines are skipped.

use crate::extract::extract_docs;
use crate::types::Field;
use std::collections::HashMap;
use std::path::Path;
use tea_protocol::Event;

/// Parse JSONL event lines, skipping blank and malformed lines.
pub(crate) fn parse_events(text: &str) -> Vec<Event> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<Event>(line) {
            out.push(ev);
        }
    }
    out
}

/// Read and parse an event log. Returns `None` when the file cannot be read;
/// individual malformed lines are skipped (a torn trailing line simply fails
/// to parse and is ignored).
pub(crate) fn read_events(path: &Path) -> Option<Vec<Event>> {
    let bytes = std::fs::read(path).ok()?;
    Some(parse_events(&String::from_utf8_lossy(&bytes)))
}

/// Map `(seq, field)` to the capped doc text for one session's events.
/// [`extract_docs`] guarantees at most one doc per `(seq, field)`.
pub(crate) fn extract_doc_map(events: &[Event]) -> HashMap<(u64, Field), String> {
    extract_docs(events).into_iter().map(|d| ((d.seq, d.field), d.text)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(seq: u64, kind: &str, data: serde_json::Value) -> String {
        serde_json::to_string(&Event {
            v: 1,
            id: format!("evt_{seq}"),
            seq,
            ts: "2026-01-01T00:00:00Z".into(),
            session_id: "ses_x".into(),
            parent_id: None,
            kind: kind.into(),
            data,
        })
        .unwrap()
    }

    #[test]
    fn parses_full_event_lines_and_skips_malformed_ones() {
        let text = format!(
            "{}\n\nnot json\n{}\n{{\"v\":1,\"seq\":9,\"type\":\"x\"}}\n",
            line(1, "message/user", json!({"content": "hello"})),
            line(2, "message/user", json!({"content": "world"}))
        );
        let events = parse_events(&text);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].seq, 1);
        assert_eq!(events[1].data["content"], "world");
        // Missing required Event fields (v/id/ts/session_id/type/data) are skipped.
        assert!(parse_events("{\"seq\":1,\"type\":\"message/user\",\"data\":{\"content\":\"x\"}}").is_empty());
        // Torn trailing line (no newline, truncated JSON) is skipped.
        let torn = format!("{}\n{{\"v\":1,\"id\":\"evt_torn\",\"seq\":2", line(1, "message/user", json!({"content": "ok"})));
        assert_eq!(parse_events(&torn).len(), 1);
    }

    #[test]
    fn doc_map_uses_seq_and_field_keys() {
        let events = parse_events(&format!(
            "{}\n{}\n",
            line(1, "message/user", json!({"content": "cache layer"})),
            line(2, "message/assistant", json!({"blocks": [{"type": "text", "text": "cache prefix"}]}))
        ));
        let map = extract_doc_map(&events);
        assert_eq!(map.get(&(1, Field::User)).map(String::as_str), Some("cache layer"));
        assert_eq!(map.get(&(1, Field::Title)).map(String::as_str), Some("cache layer"));
        assert_eq!(map.get(&(2, Field::Assistant)).map(String::as_str), Some("cache prefix"));
        assert!(!map.contains_key(&(2, Field::User)));
    }
}
