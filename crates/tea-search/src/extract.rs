//! Extraction of searchable documents from session event logs.
//!
//! One event can yield several documents, each tagged with a [`Field`]:
//!
//! | event | field | text |
//! |---|---|---|
//! | `session/created` / `session/titled` with `data.title` | `Title` | collapsed title, 80 chars |
//! | first user message (when no explicit title exists) | `Title` | collapsed, 80 chars |
//! | `message/user` `data.content` | `User` | content |
//! | `message/assistant` text blocks / `data.text` | `Assistant` | blocks joined with `\n` |
//! | `message/assistant` reasoning blocks | `Thinking` | blocks joined with `\n` |
//! | `message/assistant` tool_call blocks | `ToolName`, `ToolArgs` | names joined with ` `, argument JSON joined with `\n` |
//! | `tool/call` not covered by an assistant tool_call block | `ToolName`, `ToolArgs` | name, arguments (`arguments` or legacy `args`) |
//!
//! `tool/call` events whose `call_id` already appeared as an assistant
//! `tool_call` block are skipped so a tool call is indexed once. Every text is
//! capped at [`DOC_MAX_CHARS`] characters; the remainder is dropped and the
//! chunk metadata records `truncated = true`.
//!
//! There is at most one doc per `(seq, field)` pair: multiple blocks of the
//! same field inside one event are joined into a single doc, which lets
//! [`SessionSearch`](crate::SessionSearch) re-read a doc's text from the event
//! log by `(seq, field)` without storing the text in the index.

use crate::types::Field;
use std::collections::HashSet;
use tea_protocol::Event;

/// Maximum characters of a single indexed doc. Longer texts are cut to this
/// many chars (and the chunk metadata records `truncated = true`).
pub const DOC_MAX_CHARS: usize = 32_000;
/// Maximum characters of the title doc / `SessionHit::title`.
pub const TITLE_MAX_CHARS: usize = 80;

/// One searchable document extracted from a session event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doc {
    /// `seq` of the source event.
    pub seq: u64,
    /// Which part of the event the text came from.
    pub field: Field,
    /// `title`, `user`, `assistant`, `thinking` or `tool`.
    pub kind: String,
    /// Document text, capped at [`DOC_MAX_CHARS`] chars.
    pub text: String,
}

/// Internal extraction result (also carries the truncation flags needed for
/// chunk metadata and the title bookkeeping used by incremental sync).
#[derive(Debug, Default)]
pub(crate) struct Extracted {
    /// `(doc, truncated)` pairs in deterministic order: optional title doc
    /// first, then event docs in event order.
    pub docs: Vec<(Doc, bool)>,
    /// Title text (same as the `Title` doc's text), if any.
    pub title: Option<String>,
    /// True when the title came from `session/created` / `session/titled`
    /// rather than being derived from the first user message.
    pub title_explicit: bool,
    /// Highest `seq` seen among the events.
    pub max_seq: u64,
}

/// Cap `text` at `max` characters; returns `(capped, was_truncated)`.
pub(crate) fn cap_chars(text: &str, max: usize) -> (String, bool) {
    let mut it = text.char_indices();
    match it.nth(max) {
        Some((byte_idx, _)) => (text[..byte_idx].to_string(), true),
        None => (text.to_string(), false),
    }
}

/// Collapse whitespace runs into single spaces, trim, and truncate to
/// [`TITLE_MAX_CHARS`] chars. Returns `None` when nothing remains.
pub(crate) fn collapse_and_truncate_title(raw: &str) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let title: String = collapsed.chars().take(TITLE_MAX_CHARS).collect();
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

fn args_to_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        serde_json::Value::Object(m) if m.is_empty() => None,
        serde_json::Value::Array(a) if a.is_empty() => None,
        other => Some(other.to_string()),
    }
}

fn push_doc(out: &mut Vec<(u64, Doc, bool)>, seq: u64, field: Field, kind: &str, raw: &str) {
    if raw.trim().is_empty() {
        return;
    }
    let (text, truncated) = cap_chars(raw, DOC_MAX_CHARS);
    out.push((seq, Doc { seq, field, kind: kind.to_string(), text }, truncated));
}

/// Extract documents from `events` using the rules in the module docs.
///
/// Returns at most one doc per `(seq, field)`; the optional `Title` doc comes
/// first. Texts are capped at [`DOC_MAX_CHARS`] chars.
pub fn extract_docs(events: &[Event]) -> Vec<Doc> {
    extract_docs_detailed(events).docs.into_iter().map(|(d, _)| d).collect()
}

/// Extraction with truncation flags, title bookkeeping and max seq.
pub(crate) fn extract_docs_detailed(events: &[Event]) -> Extracted {
    let mut max_seq = 0u64;
    let mut covered_calls: HashSet<&str> = HashSet::new();
    let mut explicit_title: Option<(u64, String)> = None;
    let mut first_user_title: Option<(u64, String)> = None;

    // Pass 1: tool call ids already covered by assistant blocks, titles, max seq.
    for ev in events {
        max_seq = max_seq.max(ev.seq);
        match ev.kind.as_str() {
            "message/assistant" => {
                if let Some(blocks) = ev.data.get("blocks").and_then(|b| b.as_array()) {
                    for b in blocks {
                        if b.get("type").and_then(|t| t.as_str()) == Some("tool_call") {
                            if let Some(id) = b.get("id").and_then(|i| i.as_str()).filter(|id| !id.is_empty()) {
                                covered_calls.insert(id);
                            }
                        }
                    }
                }
            }
            "session/created" | "session/titled" => {
                if let Some(title) = ev.data.get("title").and_then(|t| t.as_str()).and_then(collapse_and_truncate_title) {
                    explicit_title = Some((ev.seq, title));
                }
            }
            "message/user" if first_user_title.is_none() => {
                if let Some(content) = ev.data.get("content").and_then(|c| c.as_str()).and_then(collapse_and_truncate_title) {
                    first_user_title = Some((ev.seq, content));
                }
            }
            _ => {}
        }
    }

    // Pass 2: docs in event order.
    let mut event_docs: Vec<(u64, Doc, bool)> = Vec::new();
    for ev in events {
        match ev.kind.as_str() {
            "message/user" => {
                if let Some(content) = ev.data.get("content").and_then(|c| c.as_str()) {
                    push_doc(&mut event_docs, ev.seq, Field::User, "user", content);
                }
            }
            "message/assistant" => {
                let mut texts: Vec<&str> = Vec::new();
                let mut reasonings: Vec<&str> = Vec::new();
                let mut tool_names: Vec<&str> = Vec::new();
                let mut tool_args: Vec<String> = Vec::new();
                if let Some(blocks) = ev.data.get("blocks").and_then(|b| b.as_array()) {
                    for b in blocks {
                        let btype = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                        match btype {
                            "text" => {
                                if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                                    if !t.trim().is_empty() {
                                        texts.push(t);
                                    }
                                }
                            }
                            "reasoning" => {
                                if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                                    if !t.trim().is_empty() {
                                        reasonings.push(t);
                                    }
                                }
                            }
                            "tool_call" => {
                                if let Some(n) = b.get("name").and_then(|n| n.as_str()) {
                                    if !n.trim().is_empty() {
                                        tool_names.push(n);
                                    }
                                }
                                if let Some(s) = b.get("arguments").and_then(args_to_text) {
                                    tool_args.push(s);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if texts.is_empty() {
                    if let Some(t) = ev.data.get("text").and_then(|t| t.as_str()) {
                        if !t.trim().is_empty() {
                            texts.push(t);
                        }
                    }
                }
                if !texts.is_empty() {
                    push_doc(&mut event_docs, ev.seq, Field::Assistant, "assistant", &texts.join("\n"));
                }
                if !reasonings.is_empty() {
                    push_doc(&mut event_docs, ev.seq, Field::Thinking, "thinking", &reasonings.join("\n"));
                }
                if !tool_names.is_empty() {
                    push_doc(&mut event_docs, ev.seq, Field::ToolName, "tool", &tool_names.join(" "));
                }
                if !tool_args.is_empty() {
                    push_doc(&mut event_docs, ev.seq, Field::ToolArgs, "tool", &tool_args.join("\n"));
                }
            }
            "tool/call" => {
                let call_id = ev.data.get("call_id").and_then(|c| c.as_str()).unwrap_or("");
                if call_id.is_empty() || !covered_calls.contains(call_id) {
                    if let Some(name) = ev.data.get("name").and_then(|n| n.as_str()) {
                        push_doc(&mut event_docs, ev.seq, Field::ToolName, "tool", name);
                    }
                    if let Some(a) = ev.data.get("arguments").or_else(|| ev.data.get("args")) {
                        if let Some(s) = args_to_text(a) {
                            push_doc(&mut event_docs, ev.seq, Field::ToolArgs, "tool", &s);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let explicit = explicit_title;
    let chosen_title = match (&explicit, &first_user_title) {
        (Some((seq, t)), _) => Some((*seq, t.clone())),
        (None, Some((seq, t))) => Some((*seq, t.clone())),
        (None, None) => None,
    };

    let mut docs: Vec<(Doc, bool)> = Vec::with_capacity(event_docs.len() + 1);
    let mut title = None;
    if let Some((seq, t)) = chosen_title {
        title = Some(t.clone());
        docs.push((Doc { seq, field: Field::Title, kind: "title".to_string(), text: t }, false));
    }
    for (_, doc, truncated) in event_docs {
        docs.push((doc, truncated));
    }
    Extracted { docs, title, title_explicit: explicit.is_some(), max_seq }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn ev(seq: u64, kind: &str, data: serde_json::Value) -> Event {
        Event {
            v: 1,
            id: format!("evt_{seq:04}"),
            seq,
            ts: "2026-01-01T00:00:00Z".to_string(),
            session_id: "ses_test".to_string(),
            parent_id: None,
            kind: kind.to_string(),
            data,
        }
    }

    #[test]
    fn extracts_user_assistant_thinking_and_tool_blocks() {
        let events = vec![
            ev(1, "session/created", json!({"cwd": "/w"})),
            ev(2, "message/user", json!({"content": "Please refactor the cache layer"})),
            ev(
                3,
                "message/assistant",
                json!({"blocks": [
                    {"type": "reasoning", "text": "thinking about cache keys"},
                    {"type": "text", "text": "I will update the cache prefix."},
                    {"type": "tool_call", "id": "c1", "name": "shell", "arguments": {"command": "cargo test cache"}}
                ]}),
            ),
            ev(4, "tool/call", json!({"call_id": "c1", "name": "shell", "args": {"command": "cargo test cache"}})),
            ev(5, "tool/call", json!({"call_id": "c2", "name": "read", "args": {"path": "src/cache.rs"}})),
            ev(6, "tool/result", json!({"call_id": "c1", "preview": "test cache::prefix ... ok"})),
        ];
        let docs = extract_docs(&events);
        let fields: Vec<(u64, Field, &str)> = docs.iter().map(|d| (d.seq, d.field, d.kind.as_str())).collect();
        assert_eq!(
            fields,
            vec![
                (2, Field::Title, "title"),
                (2, Field::User, "user"),
                (3, Field::Assistant, "assistant"),
                (3, Field::Thinking, "thinking"),
                (3, Field::ToolName, "tool"),
                (3, Field::ToolArgs, "tool"),
                (5, Field::ToolName, "tool"),
                (5, Field::ToolArgs, "tool"),
            ]
        );
        assert_eq!(docs[0].text, "Please refactor the cache layer");
        let args3 = docs.iter().find(|d| d.seq == 3 && d.field == Field::ToolArgs).unwrap();
        assert_eq!(args3.text, r#"{"command":"cargo test cache"}"#);
        let args5 = docs.iter().find(|d| d.seq == 5 && d.field == Field::ToolArgs).unwrap();
        assert_eq!(args5.text, r#"{"path":"src/cache.rs"}"#);
        // tool/call c1 was covered by the assistant block -> not indexed twice.
        assert!(!docs.iter().any(|d| d.seq == 4), "covered tool/call must be skipped: {docs:?}");
        // tool/result previews are not indexed.
        assert!(!docs.iter().any(|d| d.seq == 6));
    }

    #[test]
    fn explicit_title_preferred_and_titles_are_collapsed_and_capped() {
        let long = format!("  first   line\n\nsecond  {}", "x".repeat(120));
        let events = vec![
            ev(1, "session/created", json!({"cwd": "/w"})),
            ev(2, "message/user", json!({"content": long})),
            ev(3, "session/titled", json!({"title": "  新标题\n  cache tuning  "})),
        ];
        let docs = extract_docs(&events);
        assert_eq!(docs[0].field, Field::Title);
        assert_eq!(docs[0].seq, 3);
        assert_eq!(docs[0].text, "新标题 cache tuning");
        let user = docs.iter().find(|d| d.field == Field::User).unwrap();
        assert_eq!(user.text, long);

        // Without an explicit title the first user message is collapsed to 80 chars.
        let events = vec![ev(2, "message/user", json!({"content": long}))];
        let docs = extract_docs(&events);
        let title = &docs[0];
        assert_eq!(title.field, Field::Title);
        assert_eq!(title.seq, 2);
        assert!(!title.text.contains('\n'));
        assert_eq!(title.text.chars().count(), TITLE_MAX_CHARS);
        // session/created may carry the title too.
        let events = vec![ev(1, "session/created", json!({"title": "Created title"})), ev(2, "message/user", json!({"content": "hello"}))];
        let docs = extract_docs(&events);
        assert_eq!(docs[0].text, "Created title");
        assert_eq!(docs[0].seq, 1);
    }

    #[test]
    fn multiple_blocks_of_one_field_are_joined_into_one_doc() {
        let events = vec![
            ev(
                5,
                "message/assistant",
                json!({"blocks": [
                    {"type": "text", "text": "first part"},
                    {"type": "text", "text": "second part"},
                    {"type": "tool_call", "id": "a", "name": "read", "arguments": {"path": "a"}},
                    {"type": "tool_call", "id": "b", "name": "shell", "arguments": {"command": "ls"}}
                ]}),
            ),
            // A malformed / unknown block type is ignored.
            ev(6, "message/assistant", json!({"blocks": [{"type": "image", "media_type": "image/png", "data": "AAAA"}, {"type": "weird"}]})),
        ];
        let docs = extract_docs(&events);
        let by = |field: Field| docs.iter().find(|d| d.field == field).unwrap();
        assert_eq!(by(Field::Assistant).text, "first part\nsecond part");
        assert_eq!(by(Field::ToolName).text, "read shell");
        assert_eq!(by(Field::ToolArgs).text, "{\"path\":\"a\"}\n{\"command\":\"ls\"}");
        assert!(!docs.iter().any(|d| d.seq == 6), "empty assistant event yields no docs");
    }

    #[test]
    fn legacy_args_and_data_text_fallbacks_work() {
        let events = vec![
            ev(1, "tool/call", json!({"call_id": "x", "name": "shell", "args": {"command": "echo hi"}})),
            ev(2, "tool/call", json!({"name": "read", "arguments": {"path": "b"}})),
            ev(3, "message/assistant", json!({"text": "legacy assistant text"})),
        ];
        let docs = extract_docs(&events);
        let args: Vec<&str> = docs.iter().filter(|d| d.field == Field::ToolArgs).map(|d| d.text.as_str()).collect();
        assert_eq!(args, vec![r#"{"command":"echo hi"}"#, r#"{"path":"b"}"#]);
        assert!(docs.iter().any(|d| d.field == Field::Assistant && d.text == "legacy assistant text"));
        // Empty arguments are not docs, whitespace-only user content is skipped.
        let empty = vec![ev(1, "tool/call", json!({"call_id": "y", "arguments": {}})), ev(2, "message/user", json!({"content": "  \n "}))];
        assert!(extract_docs(&empty).is_empty());
    }

    #[test]
    fn long_docs_are_capped_and_flagged() {
        let big = "字".repeat(DOC_MAX_CHARS + 50);
        let events = vec![ev(1, "message/user", json!({"content": big}))];
        let ex = extract_docs_detailed(&events);
        let user = ex.docs.iter().find(|(d, _)| d.field == Field::User).unwrap();
        assert_eq!(user.0.text.chars().count(), DOC_MAX_CHARS);
        assert!(user.1, "truncated flag must be set");
        let title = ex.docs.iter().find(|(d, _)| d.field == Field::Title).unwrap();
        assert_eq!(title.0.text.chars().count(), TITLE_MAX_CHARS);
        assert!(!title.1);
        // Public extract_docs returns the capped texts.
        let docs = extract_docs(&events);
        assert_eq!(docs.iter().find(|d| d.field == Field::User).unwrap().text.chars().count(), DOC_MAX_CHARS);
        assert_eq!(ex.max_seq, 1);
    }

    #[test]
    fn title_only_from_events_without_user_messages() {
        let events = vec![ev(1, "session/created", json!({})), ev(2, "message/assistant", json!({"blocks": [{"type": "text", "text": "hi"}]}))];
        let ex = extract_docs_detailed(&events);
        assert!(ex.title.is_none());
        assert!(!ex.title_explicit);
        assert_eq!(ex.docs.len(), 1);
        assert_eq!(ex.docs[0].0.field, Field::Assistant);
    }
}
